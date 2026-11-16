from __future__ import annotations

from collections import deque
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import sys
import threading
import time

import numpy as np

from python_vna.controller import VnaController
from python_vna.continuous_recording import (
    ContinuousDatWriter,
    RecordingStatus,
    available_recording_directory,
)
from python_vna.daq.base import BackendCapability, BackendDevice, DaqBackendError
from python_vna.daq.replay import ReplayComplete
from python_vna.daq.software_trigger import SoftwareTriggerTimeout
from python_vna.display_transforms import (
    align_vector_to_values,
    legacy_frequency_int_vector,
    legacy_j_factor,
    transform_autospectrum,
    transform_curve,
    transform_legacy_autospectrum,
)
from python_vna.analysis_algorithms import (
    compute_cumulative_spectrum,
    compute_dynamic_stiffness,
    compute_third_octave_velocity_rms,
)
from python_vna.condition_notes import (
    condition_for_number,
    condition_number_from_path,
    read_condition_readme,
    update_condition_readme_text,
    write_condition_readme,
    write_condition_readme_text,
)
from python_vna.diagnostics import append_log
from python_vna.measurement_filter import filter_measurement_to_enabled_channels
from python_vna.impact_selection import HAMMER_FULL_SCALE_STEPS, smart_hit_active, validate_first_hit_source
from python_vna.models import (
    DEFAULT_DC_REMOVAL_CUTOFF_HZ, ChannelConfig, MeasurementSet, SavedSession, SessionConfig,
)
from python_vna.optional import require
from python_vna import __version__ as PYTHON_VNA_VERSION
from python_vna.daq.device_probe import (
    choose_hardware_backend, discover_hardware, probe_ni_devices_subprocess,
)
from python_vna.resources import resource_path
from python_vna.storage import (
    default_session_config,
    load_legacy_vna,
    load_saved_session_json,
    save_measurement_csv,
    save_measurement_hdf5,
    save_measurement_npz,
    save_legacy_vna,
    save_session_json,
)
from python_vna.ui.legend_placement import place_legend_away_from_curves
from python_vna.ui.plot_interactions import (
    CURSOR_Z,
    CURVE_Z,
    DATA_TIP_Z,
    LEGEND_Z,
    MARKER_Z,
    TRACE_ACTIVE_WIDTH,
    TRACE_CURVE_WIDTH,
    DataTipPoint,
    DataTipText,
    VnaAxisItem,
    VnaViewBox,
    _apply_text_item_style,
    _cursor_palette_for_background,
    _data_tip_anchor_for_label_drag,
    copy_widget_image_to_clipboard,
    trace_pen,
)
from python_vna.ui.diagnostic_theme import (
    DARK_TRACE_COLORS as SHARED_DARK_TRACE_COLORS,
    LIGHT_TRACE_COLORS as SHARED_LIGHT_TRACE_COLORS,
    THEMES as SHARED_UI_THEMES,
    build_acquisition_stylesheet,
    color_for_trace_name,
    color_map_for_trace_names,
    resolve_theme,
    set_button_role,
    trace_colors_for_theme as shared_trace_colors_for_theme,
)
from python_vna.update_client import (
    fetch_manifest,
    launch_updater_with_progress,
    load_update_settings,
    select_update,
)

QtCore = require("PySide6.QtCore", "python -m pip install -e .[gui]")
QtGui = require("PySide6.QtGui", "python -m pip install -e .[gui]")
QtWidgets = require("PySide6.QtWidgets", "python -m pip install -e .[gui]")
pg = require("pyqtgraph", "python -m pip install -e .[gui]")
# Keep direct imports on the compatible software renderer. python_vna.app enables
# process-local OpenGL before constructing the interactive acquisition window.
pg.setConfigOption("antialias", False)

FIXED_CHANNEL_OPTIONS_TOOLTIP = (
    "硬件量程与耦合只读，使用设备配置中的固定值，不下发通道设置。"
    "DASP 参数兼容时显示标称电压范围，实际电气量程仍待核实。")


def _expected_acquisition_stop(controller, stop_event, error) -> bool:
    if not stop_event.is_set() or isinstance(error, OSError):
        return False
    if getattr(controller, "backend", None).__class__.__name__ == "NetDaqBackend":
        from python_vna.daq.netdaq_protocol import NetDaqStopped

        return isinstance(error, NetDaqStopped)
    return True


ARCHIVE_CONTAINER_SUFFIXES = {
    ".7z",
    ".zip",
    ".rar",
    ".tar",
    ".gz",
    ".bz2",
    ".xz",
}


class _OverlayCurve(pg.PlotCurveItem):
    def paint(self, painter, option, widget=None):
        # The OpenGL curve renderer ignores QPen dash patterns.
        super().paint(painter, option, None)


class _OverlayPlotDataItem(pg.PlotDataItem):
    def __init__(self, *args, **kwargs):
        super().__init__()
        old_curve = self.curve
        old_curve.setParentItem(None)
        old_curve.deleteLater()
        self.curve = _OverlayCurve(parent=self)
        self.curve.setSegmentedLineMode("off")
        self.curve.sigClicked.connect(self.sigClicked)
        self.setData(*args, **kwargs)


@dataclass
class _OverlaySnapshot:
    context: tuple[str, str]
    curves: dict[str, tuple[np.ndarray, np.ndarray]]


def archive_member_container(path: str | Path | None) -> Path | None:
    """Return the archive path when a selected path points inside an archive."""
    if path is None:
        return None
    parts = Path(path).parts
    for index, part in enumerate(parts):
        suffix = Path(part).suffix.lower()
        if suffix in ARCHIVE_CONTAINER_SUFFIXES and index < len(parts) - 1:
            return Path(*parts[: index + 1])
    return None


def is_archive_member_path(path: str | Path | None) -> bool:
    return archive_member_container(path) is not None


def safe_file_dialog_directory(path: str | Path | None) -> str:
    if path is None:
        return str(Path.cwd())
    candidate = Path(path)
    archive_path = archive_member_container(candidate)
    if archive_path is not None:
        return str(archive_path.parent if archive_path.parent != archive_path else Path.cwd())
    return str(candidate)


def _non_native_dialog_options():
    try:
        return QtWidgets.QFileDialog.Option.DontUseNativeDialog
    except AttributeError:
        return QtWidgets.QFileDialog.DontUseNativeDialog


def get_open_file_name(parent, caption: str, directory: str | Path, file_filter: str):
    safe_directory = safe_file_dialog_directory(directory)
    try:
        return QtWidgets.QFileDialog.getOpenFileName(
            parent,
            caption,
            safe_directory,
            file_filter,
            options=_non_native_dialog_options(),
        )
    except TypeError:
        return QtWidgets.QFileDialog.getOpenFileName(parent, caption, safe_directory, file_filter)


def get_open_file_names(parent, caption: str, directory: str | Path, file_filter: str):
    safe_directory = safe_file_dialog_directory(directory)
    try:
        return QtWidgets.QFileDialog.getOpenFileNames(
            parent,
            caption,
            safe_directory,
            file_filter,
            options=_non_native_dialog_options(),
        )
    except TypeError:
        return QtWidgets.QFileDialog.getOpenFileNames(parent, caption, safe_directory, file_filter)


def get_save_file_name(parent, caption: str, directory: str | Path, file_filter: str):
    safe_directory = safe_file_dialog_directory(directory)
    try:
        return QtWidgets.QFileDialog.getSaveFileName(
            parent,
            caption,
            safe_directory,
            file_filter,
            options=_non_native_dialog_options(),
        )
    except TypeError:
        return QtWidgets.QFileDialog.getSaveFileName(parent, caption, safe_directory, file_filter)


def save_path_with_selected_suffix(path: str | Path, selected_filter: str) -> Path:
    save_path = Path(path)
    if save_path.suffix:
        return save_path
    normalized_filter = selected_filter.lower()
    if "*.json" in normalized_filter or "json" in normalized_filter:
        return save_path.with_suffix(".json")
    if "*.vna" in normalized_filter or "vna" in normalized_filter:
        return save_path.with_suffix(".vna")
    return save_path


def get_existing_directory(parent, caption: str, directory: str | Path):
    safe_directory = safe_file_dialog_directory(directory)
    try:
        return QtWidgets.QFileDialog.getExistingDirectory(
            parent,
            caption,
            safe_directory,
            options=_non_native_dialog_options(),
        )
    except TypeError:
        return QtWidgets.QFileDialog.getExistingDirectory(parent, caption, safe_directory)


class DetachedPlotWindow(QtWidgets.QDialog):
    def __init__(self, parent=None, status_callback=None):
        super().__init__(None)
        self._status_callback = status_callback
        self.setWindowTitle("Current Plot Window")
        self.resize(900, 700)
        self._theme: dict[str, object] = {}
        self._data_tip_enabled = False
        self._curves: dict[str, dict[str, tuple[np.ndarray, np.ndarray]]] = {
            "top": {},
            "bottom": {},
        }
        self._log_modes: dict[str, dict[str, bool]] = {
            "top": {"x": False, "y": False},
            "bottom": {"x": False, "y": False},
        }
        self._data_tip_items: dict[str, list[dict[str, object]]] = {
            "top": [],
            "bottom": [],
        }
        self._suppress_next_plot_context_menu = False

        layout = QtWidgets.QVBoxLayout(self)
        toolbar = QtWidgets.QHBoxLayout()
        toolbar.setContentsMargins(0, 0, 0, 0)
        toolbar.setSpacing(6)
        self.data_tip_button = QtWidgets.QToolButton()
        self.data_tip_button.setText("数据标注")
        self.data_tip_button.setCheckable(True)
        self.data_tip_button.toggled.connect(self._toggle_data_tip_mode)
        self.clear_tips_button = QtWidgets.QToolButton()
        self.clear_tips_button.setText("清除标注")
        self.clear_tips_button.clicked.connect(self._clear_all_data_tips)
        self.auto_scale_button = QtWidgets.QToolButton()
        self.auto_scale_button.setText("自动范围")
        self.auto_scale_button.clicked.connect(self._auto_scale_all_plots)
        toolbar.addWidget(self.data_tip_button)
        toolbar.addWidget(self.clear_tips_button)
        toolbar.addWidget(self.auto_scale_button)
        toolbar.addStretch(1)
        layout.addLayout(toolbar)

        self.upper_plot = pg.PlotWidget(title="Upper")
        self.lower_plot = pg.PlotWidget(title="Lower")
        for key, plot in (("top", self.upper_plot), ("bottom", self.lower_plot)):
            legend = plot.addLegend(
                offset=(3, 2),
                labelTextSize="8pt",
                colCount=4,
                horSpacing=4,
                verSpacing=-2,
                sampleType=CompactLegendSample,
            )
            legend.setZValue(LEGEND_Z)
            plot.getPlotItem().setMenuEnabled(False)
            self._attach_plot_context_menu(key, plot)
            self._attach_data_tip_clicks(key, plot)
        layout.addWidget(self.upper_plot, 1)
        layout.addWidget(self.lower_plot, 1)
        if parent is not None and hasattr(parent, "_theme"):
            self.apply_theme(parent._theme())

    def set_plot_data(self, panels: dict[str, dict[str, object]]) -> None:
        for key, plot in (("top", self.upper_plot), ("bottom", self.lower_plot)):
            panel = panels.get(key, {})
            curves = panel.get("curves", {})
            self._data_tip_items[key].clear()
            plot.clear()
            legend = plot.plotItem.legend
            if legend is not None:
                legend.clear()
            plot.setTitle(str(panel.get("title", "Upper" if key == "top" else "Lower")))
            plot.setLabel("bottom", str(panel.get("x_label", "X")))
            plot.setLabel("left", str(panel.get("y_label", "Y")))
            plot.setLogMode(
                x=bool(panel.get("log_x", False)),
                y=bool(panel.get("log_y", False)),
            )
            self._apply_plot_theme(plot)
            self._log_modes[key] = {
                "x": bool(panel.get("log_x", False)),
                "y": bool(panel.get("log_y", False)),
            }
            self._curves[key] = {}
            if not isinstance(curves, dict):
                continue
            trace_colors = MainWindow.trace_colors_for_theme(self._theme)
            panel_color_map = panel.get("colors", {}) if isinstance(panel.get("colors", {}), dict) else {}
            stable_color_map = color_map_for_trace_names(list(curves.keys()), trace_colors)
            for index, (trace_name, curve) in enumerate(curves.items()):
                x_data, y_data = curve
                x_arr = np.asarray(x_data, dtype=float)
                y_arr = np.asarray(y_data, dtype=float)
                if x_arr.size == 0 or y_arr.size == 0:
                    continue
                point_count = min(x_arr.size, y_arr.size)
                self._curves[key][trace_name] = (
                    x_arr[:point_count].copy(),
                    y_arr[:point_count].copy(),
                )
                color = (
                    panel_color_map.get(trace_name)
                    or stable_color_map.get(str(trace_name).strip())
                    or color_for_trace_name(trace_name, trace_colors)
                )
                plot.plot(
                    x_arr[:point_count],
                    y_arr[:point_count],
                    pen=trace_pen(color),
                    name=str(panel.get("legend_names", {}).get(trace_name, trace_name))
                    if isinstance(panel.get("legend_names", {}), dict)
                    else str(trace_name),
                )
            self._auto_range_plot(key)

    def apply_theme(self, theme: dict[str, object]) -> None:
        self._theme = dict(theme)
        on_accent = self._theme.get("on_accent", "#ffffff")
        self.setStyleSheet(
            MainWindow._theme_stylesheet(
                f"""
                QDialog {{
                    background: @window_bg@;
                    color: @text@;
                }}
                QToolButton {{
                    background: @control_bg@;
                    color: @text@;
                    font-weight: 600;
                    border: 1px solid @control_border@;
                    border-radius: 4px;
                    padding: 4px 10px;
                    min-height: 22px;
                }}
                QToolButton:hover {{
                    background: @cell_bg@;
                    border-color: @accent@;
                    color: @accent@;
                }}
                QToolButton:checked {{
                    background: @accent_alt@;
                    border-color: @accent_alt@;
                    color: {on_accent};
                }}
                QToolButton[role="primary"] {{
                    background: @accent@;
                    color: {on_accent};
                    border-color: @accent@;
                }}
                """,
                self._theme,
            )
        )
        for plot in (self.upper_plot, self.lower_plot):
            self._apply_plot_theme(plot)

    def _apply_plot_theme(self, plot) -> None:
        if not self._theme:
            return
        plot.setBackground(str(self._theme["plot_bg"]))
        plot.showGrid(x=True, y=True, alpha=float(self._theme["grid_alpha"]))
        legend = plot.plotItem.legend
        if legend is not None:
            legend.setBrush(pg.mkBrush(*self._theme["legend_bg"]))
            legend.setPen(
                pg.mkPen(
                    str(self._theme.get("legend_border", self._theme["legend_text"])),
                    width=0.8,
                )
            )
            legend.opts["labelTextColor"] = str(self._theme["legend_text"])
            for _sample, label in legend.items:
                label.setText(label.text, color=str(self._theme["legend_text"]))
        for axis_name in ("left", "bottom"):
            axis = plot.getAxis(axis_name)
            axis.setPen(pg.mkPen(str(self._theme["axis"])))
            axis.setTextPen(pg.mkPen(str(self._theme["axis"])))
        plot.getPlotItem().titleLabel.item.setDefaultTextColor(
            QtGui.QColor(str(self._theme["axis"]))
        )

    def _toggle_data_tip_mode(self, enabled: bool) -> None:
        self._data_tip_enabled = enabled
        self._show_status(f"Detached plot Data Tip mode {'on' if enabled else 'off'}")

    def _auto_scale_all_plots(self) -> None:
        self._auto_range_plot("top")
        self._auto_range_plot("bottom")
        self._show_status("Auto-scaled detached plots")

    def _plot_for_key(self, key: str):
        return self.upper_plot if key == "top" else self.lower_plot

    def _auto_range_plot(self, key: str) -> None:
        plot = self._plot_for_key(key)
        curves = self._curves.get(key, {})
        if not curves:
            plot.enableAutoRange()
            self._auto_place_legend(key)
            return
        x_extent = self._detached_curve_extent(key, axis=0)
        y_extent = self._detached_curve_extent(key, axis=1)
        if x_extent is None or y_extent is None:
            plot.enableAutoRange()
            self._auto_place_legend(key)
            return
        if self._log_modes[key]["x"]:
            plot.setXRange(np.log10(x_extent[0]), np.log10(x_extent[1]), padding=0.03)
        else:
            plot.setXRange(x_extent[0], x_extent[1], padding=0.03)
        if self._log_modes[key]["y"]:
            plot.setYRange(np.log10(y_extent[0]), np.log10(y_extent[1]), padding=0.06)
        else:
            plot.setYRange(y_extent[0], y_extent[1], padding=0.06)
        self._auto_place_legend(key)

    def _detached_curve_extent(self, key: str, *, axis: int) -> tuple[float, float] | None:
        values: list[np.ndarray] = []
        log_enabled = bool(self._log_modes[key]["x" if axis == 0 else "y"])
        for curve in self._curves.get(key, {}).values():
            arr = np.asarray(curve[axis], dtype=float).ravel()
            arr = arr[np.isfinite(arr)]
            if log_enabled:
                arr = arr[arr > 0.0]
            if arr.size:
                values.append(arr)
        if not values:
            return None
        combined = np.concatenate(values)
        minimum = float(np.min(combined))
        maximum = float(np.max(combined))
        if maximum > minimum:
            return minimum, maximum
        if log_enabled:
            return max(minimum / 10.0, 1e-300), max(maximum * 10.0, 1e-299)
        delta = max(abs(minimum) * 0.05, 1.0)
        return minimum - delta, maximum + delta

    def _auto_place_legend(self, key: str) -> None:
        plot = self._plot_for_key(key)
        place_legend_away_from_curves(
            plot,
            self._curves.get(key, {}),
            log_x=bool(self._log_modes[key]["x"]),
            log_y=bool(self._log_modes[key]["y"]),
            default_offset=(3, 2),
        )

    def _x_to_plot_coord(self, key: str, value: float) -> float:
        if self._log_modes[key]["x"]:
            return float(np.log10(max(value, 1e-300)))
        return value

    def _y_to_plot_coord(self, key: str, value: float) -> float:
        if self._log_modes[key]["y"]:
            return float(np.log10(max(value, 1e-300)))
        return value

    def _x_from_plot_coord(self, key: str, value: float) -> float:
        if self._log_modes[key]["x"]:
            return float(10.0 ** value)
        return value

    def _y_from_plot_coord(self, key: str, value: float) -> float:
        if self._log_modes[key]["y"]:
            return float(10.0 ** value)
        return value

    def _scene_to_data_point(self, key: str, scene_pos) -> tuple[float, float]:
        plot = self._plot_for_key(key)
        mouse_point = plot.getPlotItem().vb.mapSceneToView(scene_pos)
        return (
            self._x_from_plot_coord(key, float(mouse_point.x())),
            self._y_from_plot_coord(key, float(mouse_point.y())),
        )

    def _nearest_curve_point(
        self, key: str, click_x: float, click_y: float, trace_name: str | None = None
    ) -> tuple[str | None, float | None, float | None]:
        curves = self._curves.get(key, {})
        if trace_name in curves:
            iterable = [(trace_name, curves[trace_name])]
        else:
            iterable = list(curves.items())
        if not iterable:
            return None, None, None
        plot = self._plot_for_key(key)
        x_range, y_range = plot.viewRange()
        x_span = max(abs(float(x_range[1] - x_range[0])), 1e-9)
        y_span = max(abs(float(y_range[1] - y_range[0])), 1e-9)
        click_plot_x = self._x_to_plot_coord(key, click_x)
        click_plot_y = self._y_to_plot_coord(key, click_y)
        best: tuple[float, str, float, float] | None = None
        for name, (x_data, y_data) in iterable:
            x_arr = np.asarray(x_data, dtype=float)
            y_arr = np.asarray(y_data, dtype=float)
            count = min(x_arr.size, y_arr.size)
            if count == 0:
                continue
            x_arr = x_arr[:count]
            y_arr = y_arr[:count]
            finite = np.isfinite(x_arr) & np.isfinite(y_arr)
            if self._log_modes[key]["x"]:
                finite &= x_arr > 0.0
            if self._log_modes[key]["y"]:
                finite &= y_arr > 0.0
            if not np.any(finite):
                continue
            x_arr = x_arr[finite]
            y_arr = y_arr[finite]
            plot_x = np.asarray([self._x_to_plot_coord(key, float(value)) for value in x_arr])
            plot_y = np.asarray([self._y_to_plot_coord(key, float(value)) for value in y_arr])
            scores = ((plot_x - click_plot_x) / x_span) ** 2 + ((plot_y - click_plot_y) / y_span) ** 2
            index = int(np.nanargmin(scores))
            score = float(scores[index])
            if best is None or score < best[0]:
                best = (score, str(name), float(x_arr[index]), float(y_arr[index]))
        if best is None:
            return None, None, None
        return best[1], best[2], best[3]

    def _data_tip_anchor_for_plot_point(self, key: str, plot_x: float, plot_y: float) -> tuple[float, float]:
        plot = self._plot_for_key(key)
        try:
            x_range, y_range = plot.viewRange()
        except Exception:
            return (-0.05, 1.05)
        x_span = max(float(x_range[1] - x_range[0]), 1e-20)
        y_span = max(float(y_range[1] - y_range[0]), 1e-20)
        near_right = (float(plot_x) - float(x_range[0])) / x_span > 0.72
        near_top = (float(plot_y) - float(y_range[0])) / y_span > 0.72
        return (1.05 if near_right else -0.05, -0.05 if near_top else 1.05)

    def _update_data_tip_position(
        self, key: str, data_tip: dict[str, object], tip_x: float, tip_y: float
    ) -> None:
        plot_x = self._x_to_plot_coord(key, tip_x)
        plot_y = self._y_to_plot_coord(key, tip_y)
        data_tip["x"] = tip_x
        data_tip["y"] = tip_y
        data_tip["point"].setData([plot_x], [plot_y])
        data_tip["text"].setText(f"X {tip_x:.6g}\nY {tip_y:.6g}")
        if hasattr(data_tip["text"], "setAnchor"):
            data_tip["text"].setAnchor(
                data_tip.get("label_anchor")
                if data_tip.get("label_anchor_manual")
                else self._data_tip_anchor_for_plot_point(key, plot_x, plot_y)
            )
        data_tip["text"].setPos(plot_x, plot_y)

    def _drag_data_tip_label_to_scene_pos(
        self, key: str, data_tip: dict[str, object], scene_pos
    ) -> bool:
        plot = self._plot_for_key(key)
        mouse_point = plot.getPlotItem().vb.mapSceneToView(scene_pos)
        point_x = self._x_to_plot_coord(key, float(data_tip["x"]))
        point_y = self._y_to_plot_coord(key, float(data_tip["y"]))
        anchor = _data_tip_anchor_for_label_drag(
            float(mouse_point.x()),
            float(mouse_point.y()),
            point_x,
            point_y,
        )
        data_tip["label_anchor"] = anchor
        data_tip["label_anchor_manual"] = True
        data_tip["text"].setAnchor(anchor)
        self._show_status(f"{key.title()} plot data tip label moved")
        return True

    def _drag_data_tip_to_scene_pos(
        self, key: str, data_tip: dict[str, object], scene_pos
    ) -> bool:
        click_x, click_y = self._scene_to_data_point(key, scene_pos)
        _trace, tip_x, tip_y = self._nearest_curve_point(
            key, click_x, click_y, str(data_tip.get("trace") or "")
        )
        if tip_x is None or tip_y is None:
            return False
        self._update_data_tip_position(key, data_tip, tip_x, tip_y)
        self._show_status(f"{key.title()} plot data tip moved: x={tip_x:.4g}, y={tip_y:.4g}")
        return True

    def _place_data_tip(self, key: str, click_x: float, click_y: float) -> bool:
        trace_name, tip_x, tip_y = self._nearest_curve_point(key, click_x, click_y)
        if trace_name is None or tip_x is None or tip_y is None:
            return False
        plot = self._plot_for_key(key)
        plot_x = self._x_to_plot_coord(key, tip_x)
        plot_y = self._y_to_plot_coord(key, tip_y)
        data_tip: dict[str, object] = {
            "trace": trace_name,
            "x": tip_x,
            "y": tip_y,
        }
        point = DataTipPoint(
            [plot_x],
            [plot_y],
            size=9,
            symbol="o",
            brush=pg.mkBrush("#fff59d"),
            pen=pg.mkPen("#111111", width=0.8),
            pxMode=True,
            on_drag=lambda scene_pos, plot_key=key, tip=data_tip: self._drag_data_tip_to_scene_pos(
                plot_key, tip, scene_pos
            ),
            on_context_menu=lambda screen_pos, plot_key=key, tip=data_tip: self._show_data_tip_menu(
                plot_key, tip, screen_pos
            ),
        )
        point.setZValue(DATA_TIP_Z + 1)
        text = DataTipText(
            text=f"X {tip_x:.6g}\nY {tip_y:.6g}",
            color="#111111",
            anchor=self._data_tip_anchor_for_plot_point(key, plot_x, plot_y),
            fill=pg.mkBrush(255, 245, 157, 230),
            border=pg.mkPen("#111111", width=0.8),
            on_context_menu=lambda screen_pos, plot_key=key, tip=data_tip: self._show_data_tip_menu(
                plot_key, tip, screen_pos
            ),
            on_drag=lambda scene_pos, plot_key=key, tip=data_tip: self._drag_data_tip_label_to_scene_pos(
                plot_key, tip, scene_pos
            ),
        )
        text.setZValue(DATA_TIP_Z + 2)
        text.setPos(plot_x, plot_y)
        plot.addItem(point)
        plot.addItem(text)
        data_tip["point"] = point
        data_tip["text"] = text
        self._data_tip_items[key].append(data_tip)
        self._show_status(f"{key.title()} plot data tip: x={tip_x:.4g}, y={tip_y:.4g}")
        return True

    def _clear_data_tips(self, key: str) -> None:
        plot = self._plot_for_key(key)
        for data_tip in list(self._data_tip_items[key]):
            plot.removeItem(data_tip["point"])
            plot.removeItem(data_tip["text"])
        self._data_tip_items[key].clear()

    def _clear_all_data_tips(self) -> None:
        self._clear_data_tips("top")
        self._clear_data_tips("bottom")
        self._show_status("Cleared detached plot data tips")

    def _delete_data_tip(self, key: str, data_tip: dict[str, object]) -> bool:
        if data_tip not in self._data_tip_items[key]:
            return False
        plot = self._plot_for_key(key)
        plot.removeItem(data_tip["point"])
        plot.removeItem(data_tip["text"])
        self._data_tip_items[key].remove(data_tip)
        self._show_status(f"Deleted {key} detached plot data tip")
        return True

    def _build_data_tip_menu(self) -> tuple[QtWidgets.QMenu, dict[str, QtGui.QAction]]:
        menu = QtWidgets.QMenu(self)
        actions = {
            "delete_this": menu.addAction("删除当前标注"),
            "delete_all": menu.addAction("删除全部标注"),
        }
        return menu, actions

    def _show_data_tip_menu(self, key: str, data_tip: dict[str, object], screen_pos) -> None:
        self._suppress_plot_context_menu_once()
        menu, actions = self._build_data_tip_menu()
        action = menu.exec(QtCore.QPoint(int(screen_pos.x()), int(screen_pos.y())))
        if action is actions["delete_this"]:
            self._delete_data_tip(key, data_tip)
        elif action is actions["delete_all"]:
            self._clear_all_data_tips()

    def _suppress_plot_context_menu_once(self) -> None:
        self._suppress_next_plot_context_menu = True

    def _build_plot_context_menu(
        self, key: str, scene_pos=None
    ) -> tuple[QtWidgets.QMenu, dict[str, QtGui.QAction]]:
        menu = QtWidgets.QMenu(self)
        actions: dict[str, QtGui.QAction] = {}
        actions["auto_scale"] = menu.addAction("自动范围")
        actions["data_tip"] = menu.addAction("数据标注")
        actions["data_tip"].setCheckable(True)
        actions["data_tip"].setChecked(self._data_tip_enabled)
        actions["data_tip"].setEnabled(scene_pos is not None and bool(self._curves.get(key)))
        actions["clear_data_tips"] = menu.addAction("清除数据标注")
        actions["clear_data_tips"].setEnabled(bool(self._data_tip_items[key]))
        return menu, actions

    def _show_plot_context_menu(self, key: str, scene_pos, screen_pos) -> None:
        menu, actions = self._build_plot_context_menu(key, scene_pos)
        action = menu.exec(QtCore.QPoint(int(screen_pos.x()), int(screen_pos.y())))
        if action is actions["auto_scale"]:
            self._plot_for_key(key).enableAutoRange()
        elif action is actions["data_tip"]:
            self.data_tip_button.setChecked(not self._data_tip_enabled)
        elif action is actions["clear_data_tips"]:
            self._clear_data_tips(key)

    def _attach_plot_context_menu(self, key: str, plot) -> None:
        def _handle_click(event):
            if event.button() != QtCore.Qt.RightButton:
                return
            if not plot.sceneBoundingRect().contains(event.scenePos()):
                return
            event.accept()
            if self._suppress_next_plot_context_menu:
                self._suppress_next_plot_context_menu = False
                return
            self._show_plot_context_menu(key, event.scenePos(), event.screenPos())

        plot.scene().sigMouseClicked.connect(_handle_click)

    def _attach_data_tip_clicks(self, key: str, plot) -> None:
        def _handle_click(event):
            if event.button() != QtCore.Qt.LeftButton:
                return
            if not self._data_tip_enabled:
                return
            if not plot.sceneBoundingRect().contains(event.scenePos()):
                return
            event.accept()
            click_x, click_y = self._scene_to_data_point(key, event.scenePos())
            self._place_data_tip(key, click_x, click_y)

        plot.scene().sigMouseClicked.connect(_handle_click)

    def _show_status(self, message: str) -> None:
        if self._status_callback is not None:
            self._status_callback(message)


class ComboBoxDelegate(QtWidgets.QStyledItemDelegate):
    def __init__(self, items: list[str], parent=None):
        super().__init__(parent)
        self._items = items

    def createEditor(self, parent, _option, _index):
        editor = QtWidgets.QComboBox(parent)
        editor.addItems(self._items(_index.row()) if callable(self._items) else self._items)
        return editor

    def setEditorData(self, editor, index) -> None:
        text = str(index.data() or "")
        position = editor.findText(text, QtCore.Qt.MatchFixedString)
        editor.setCurrentIndex(max(position, 0))

    def setModelData(self, editor, model, index) -> None:
        model.setData(index, editor.currentText())

    def updateEditorGeometry(self, editor, option, _index) -> None:
        editor.setGeometry(option.rect)


class CompactLegendSample(pg.graphicsItems.LegendItem.ItemSample):
    def __init__(self, item):
        super().__init__(item)
        self.setFixedWidth(18)
        self.setFixedHeight(14)

    def boundingRect(self):
        return QtCore.QRectF(0, 0, 18, 14)

    def paint(self, p, *args):
        opts = self.item.opts
        pen = pg.mkPen(opts["pen"])
        pen.setWidthF(max(2.0, pen.widthF()))
        p.setPen(pen)
        p.drawLine(0, 7, 18, 7)


class CompactDoubleSpinBox(QtWidgets.QDoubleSpinBox):
    def textFromValue(self, value: float) -> str:
        text = f"{value:.6g}"
        if "e" in text or "E" in text:
            return text
        if "." in text:
            text = text.rstrip("0").rstrip(".")
        return text or "0"


class MCSetupDialog(QtWidgets.QDialog):
    HEADERS = [
        "On/Off",
        "Full Scale",
        "Coupling",
        "Offset",
        "Label",
        "EU/Volt",
        "EU",
        "Per EU",
        "Invert",
        "0 dB Vref",
    ]

    def __init__(self, main_window: "MainWindow") -> None:
        super().__init__(main_window)
        self.main_window = main_window
        self.setWindowTitle("通道设置")
        self.setFixedWidth(930)
        self.setStyleSheet(main_window._mc_setup_dialog_stylesheet())
        layout = QtWidgets.QVBoxLayout(self)
        layout.setContentsMargins(6, 6, 6, 6)
        layout.setSpacing(6)

        self.table = QtWidgets.QTableWidget(0, len(self.HEADERS))
        self.table.setHorizontalHeaderLabels(self.HEADERS)
        if (main_window.controller.backend.__class__.__name__ == "NetDaqBackend"
                and main_window.controller.backend.settings.transport == "usb"):
            self.table.horizontalHeaderItem(2).setText("输入模式")
        self.table.verticalHeader().setVisible(False)
        self.table.setSelectionBehavior(QtWidgets.QAbstractItemView.SelectRows)
        self.table.setSelectionMode(QtWidgets.QAbstractItemView.SingleSelection)
        self.table.setEditTriggers(
            QtWidgets.QAbstractItemView.DoubleClicked
            | QtWidgets.QAbstractItemView.EditKeyPressed
            | QtWidgets.QAbstractItemView.SelectedClicked
        )
        self.table.setItemDelegateForColumn(
            1,
            ComboBoxDelegate(
                main_window._channel_full_scale_options,
                self.table,
            ),
        )
        self.table.setItemDelegateForColumn(
            2, ComboBoxDelegate(main_window._channel_coupling_options, self.table)
        )
        self.table.setItemDelegateForColumn(
            7, ComboBoxDelegate(main_window.CHANNEL_PER_EU_OPTIONS, self.table)
        )
        header = self.table.horizontalHeader()
        header.setSectionResizeMode(QtWidgets.QHeaderView.Interactive)
        for col, width in enumerate((98, 104, 108, 72, 124, 82, 94, 70, 58, 86)):
            self.table.setColumnWidth(col, width)
        self.table.verticalHeader().setDefaultSectionSize(24)
        self.table.setHorizontalScrollBarPolicy(QtCore.Qt.ScrollBarAlwaysOff)
        self.table.setVerticalScrollBarPolicy(QtCore.Qt.ScrollBarAlwaysOff)
        self.table.setFixedWidth(902)
        self.table.itemChanged.connect(self._item_changed)
        layout.addWidget(self.table)

        self.reference_row = QtWidgets.QWidget()
        reference_layout = QtWidgets.QHBoxLayout(self.reference_row)
        reference_layout.setContentsMargins(0, 0, 0, 0)
        reference_layout.addWidget(QtWidgets.QLabel("传函参考通道"))
        self.reference_combo = QtWidgets.QComboBox()
        self.reference_combo.setMinimumWidth(140)
        reference_layout.addWidget(self.reference_combo)
        reference_layout.addWidget(QtWidgets.QLabel("xfer / coh 使用此参考通道；触发通道独立设置"))
        reference_layout.addStretch(1)
        self.reference_row.setVisible(not main_window._first_channel_locked())
        layout.addWidget(self.reference_row)
        if main_window.controller.backend.__class__.__name__ == "NetDaqBackend":
            mode_note = QtWidgets.QLabel(
                "已启用 USB 模式控制的通道可选择 DC / IEPE，下次开始采集前写入并回读。"
                "USB2404 输入固定为 ±10 V；较小电压仅设置显示、触发和过载剔除的软件范围，"
                "不改变 ADC 增益。其他前端模式仍只读，IEPE 电流未确认。")
            mode_note.setWordWrap(True)
            layout.addWidget(mode_note)

        bottom = QtWidgets.QHBoxLayout()
        self.set_all_checkbox = QtWidgets.QCheckBox("设置 Ch 3 至 Ch 4 =")
        self.copy_source_combo = QtWidgets.QComboBox()
        self.copy_source_combo.addItems(["Ch 1", "Ch 2", "Ch 3", "Ch 4"])
        if main_window.controller.backend.__class__.__name__ == "NetDaqBackend":
            for control in (self.set_all_checkbox, self.copy_source_combo):
                control.setEnabled(False)
                control.setToolTip("此弹窗尚未实现批量复制，请逐通道编辑并应用。")
        self.apply_button = QtWidgets.QPushButton("应用")
        self.undo_button = QtWidgets.QPushButton("撤销")
        self.save_as_button = QtWidgets.QPushButton("另存为")
        self.close_button = QtWidgets.QPushButton("关闭")
        bottom.addWidget(self.set_all_checkbox)
        bottom.addWidget(self.copy_source_combo)
        bottom.addStretch(1)
        bottom.addWidget(self.apply_button)
        bottom.addWidget(self.undo_button)
        bottom.addWidget(self.save_as_button)
        bottom.addWidget(self.close_button)
        layout.addLayout(bottom)

        self.apply_button.clicked.connect(self._apply_to_main)
        self.undo_button.clicked.connect(self.reload_from_main)
        self.save_as_button.clicked.connect(main_window._save_session)
        self.close_button.clicked.connect(self.accept)
        self.reload_from_main()
        idle = main_window._acquisition_thread is None and main_window._recording_thread is None
        self.save_as_button.setEnabled(idle)
        if not main_window._first_channel_locked() and not idle:
            self.table.setEnabled(False)
            self.apply_button.setEnabled(False)
        self.setFixedHeight(self.sizeHint().height())

    def _fit_table_height(self) -> None:
        header_height = self.table.horizontalHeader().sizeHint().height()
        row_height = sum(self.table.rowHeight(row) for row in range(self.table.rowCount()))
        frame_height = self.table.frameWidth() * 2
        self.table.setFixedHeight(header_height + row_height + frame_height + 10)

    def reload_from_main(self) -> None:
        self.table.blockSignals(True)
        source = self.main_window.channel_table
        self.table.setRowCount(source.rowCount())
        for row in range(source.rowCount()):
            enabled = source.item(row, 0).checkState() == QtCore.Qt.Checked
            full_scale = source.item(row, 9).text()
            unit = source.item(row, 8).text()
            row_values = [
                f"Ch {row + 1}",
                "Auto" if full_scale.startswith("-") else self.main_window._format_full_scale_option(float(full_scale)),
                source.item(row, 6).text(),
                source.item(row, 11).text(),
                source.item(row, 10).text(),
                source.item(row, 7).text(),
                unit,
                source.item(row, 12).text(),
                "",
                source.item(row, 13).text(),
            ]
            row_values[2] = self.main_window._channel_coupling_label(row)
            if self.main_window._channel_range_is_nominal(row):
                row_values[1] += "（标称）"
            for col, value in enumerate(row_values):
                item = self.table.item(row, col)
                if item is None:
                    item = QtWidgets.QTableWidgetItem()
                    self.table.setItem(row, col, item)
                item.setText(value)
                item.setTextAlignment(QtCore.Qt.AlignCenter)
                if col == 0:
                    flags = item.flags() | QtCore.Qt.ItemIsUserCheckable | QtCore.Qt.ItemIsEnabled
                    flags &= ~QtCore.Qt.ItemIsEditable
                    item.setFlags(flags)
                    item.setCheckState(QtCore.Qt.Checked if enabled else QtCore.Qt.Unchecked)
                    if row == 0 and self.main_window._first_channel_locked():
                        item.setFlags(item.flags() & ~QtCore.Qt.ItemIsEnabled)
                        item.setCheckState(QtCore.Qt.Checked)
                elif col in (1, 2):
                    writable = (self.main_window._channel_coupling_writable(row) if col == 2
                                else self.main_window._channel_full_scale_writable(row))
                    item.setFlags(
                        item.flags() | QtCore.Qt.ItemIsEditable if writable
                        else item.flags() & ~QtCore.Qt.ItemIsEditable)
                    item.setToolTip(
                        self.main_window._channel_full_scale_tooltip(row) if col == 1 and writable
                        else "" if writable else FIXED_CHANNEL_OPTIONS_TOOLTIP)
                elif col in (3, 8) and not self.main_window._channel_offset_writable():
                    item.setFlags(item.flags() & ~QtCore.Qt.ItemIsEditable)
                    item.setToolTip("此后端未实现硬件偏移或极性设置；自动去直流请使用文件菜单中的软件高通。")
        self._sync_reference_options(reset=True)
        self.table.blockSignals(False)
        self._fit_table_height()

    def _sync_reference_options(self, *, reset: bool = False) -> None:
        reference = (self.main_window._current_reference_name() if reset
                     else self.reference_combo.currentData())
        with QtCore.QSignalBlocker(self.reference_combo):
            self.reference_combo.clear()
            for row in range(self.table.rowCount()):
                if self.table.item(row, 0).checkState() != QtCore.Qt.Checked:
                    continue
                name = self.main_window.channel_table.item(row, 1).text()
                label = self.table.item(row, 4).text().strip()
                self.reference_combo.addItem(f"Ch{row + 1}" + (f" ({label})" if label else ""), name)
            index = self.reference_combo.findData(reference)
            self.reference_combo.setCurrentIndex(max(0, index))
        self.reference_combo.setEnabled(
            self.main_window._acquisition_thread is None and self.main_window._recording_thread is None)

    def _item_changed(self, item: QtWidgets.QTableWidgetItem) -> None:
        if item.column() == 0:
            self._enforce_channel_enable_rules(item.row())
        if item.column() in (0, 4):
            self._sync_reference_options()
        self.apply_button.setEnabled(True)

    def _enforce_channel_enable_rules(self, changed_row: int) -> None:
        if self.table.rowCount() == 0:
            return
        self.table.blockSignals(True)
        first_item = self.table.item(0, 0)
        if first_item is not None and self.main_window._first_channel_locked():
            first_item.setCheckState(QtCore.Qt.Checked)
        if not any(
            self.table.item(row, 0) is not None
            and self.table.item(row, 0).checkState() == QtCore.Qt.Checked
            for row in range(self.table.rowCount())
        ):
            row = max(0, min(changed_row, self.table.rowCount() - 1))
            item = self.table.item(row, 0) or first_item
            if item is not None:
                item.setCheckState(QtCore.Qt.Checked)
        self.table.blockSignals(False)

    def _apply_to_main(self) -> None:
        target = self.main_window.channel_table
        full_scale_changed_aliases: set[str] = set()
        trigger_full_scale_changed = False
        for row in range(min(self.table.rowCount(), target.rowCount())):
            old_aliases = self.main_window._channel_aliases_for_table_row(row)
            old_full_scale = self.main_window._channel_table_full_scale(row)
            enabled_item = self.table.item(row, 0)
            target.item(row, 0).setCheckState(
                QtCore.Qt.Checked
                if enabled_item is not None and enabled_item.checkState() == QtCore.Qt.Checked
                else QtCore.Qt.Unchecked
            )
            if self.main_window._channel_full_scale_writable(row):
                full_scale_text = self.table.item(row, 1).text().strip()
                value = self.main_window._parse_full_scale_text(full_scale_text, 10.0)
                target.item(row, 9).setText(
                    f"{self.main_window._normalize_channel_full_scale(row, value):.6g}"
                )
            if self.main_window._channel_coupling_writable(row):
                target.item(row, 6).setText(
                    self.main_window._parse_channel_coupling(row, self.table.item(row, 2).text()))
            if self.main_window._channel_offset_writable():
                target.item(row, 11).setText(f"{self.main_window._parse_float(self.table.item(row, 3).text(), 0.0):.6g}")
            target.item(row, 10).setText(self.table.item(row, 4).text().strip())
            target.item(row, 7).setText(f"{self.main_window._parse_float(self.table.item(row, 5).text(), 1.0):.6g}")
            target.item(row, 8).setText(self.table.item(row, 6).text().strip() or "V")
            target.item(row, 12).setText(self.table.item(row, 7).text().strip() or "/Volt")
            target.item(row, 13).setText(f"{self.main_window._parse_float(self.table.item(row, 9).text(), 1.0):.6g}")
            self.main_window._apply_bias_defaults_to_table_row(row)
            new_full_scale = self.main_window._channel_table_full_scale(row)
            if not np.isclose(old_full_scale, new_full_scale, rtol=1e-12, atol=1e-12):
                full_scale_changed_aliases.update(old_aliases)
                full_scale_changed_aliases.update(self.main_window._channel_aliases_for_table_row(row))
                if (self.main_window._channel_software_full_scale_limit(row) is not None
                        and row == self.main_window._trigger_channel_index()):
                    trigger_full_scale_changed = True
        if not self.main_window._first_channel_locked() and self.reference_combo.currentData():
            self.main_window.session.acquisition.reference_channel = self.reference_combo.currentData()
        self.main_window._rebuild_channel_list()
        self.main_window._sync_channel_grid()
        self.main_window._reload_channel_selectors(include_new_responses=True)
        self.main_window._load_channel_editor_from_row(self.main_window.channel_list.currentRow())
        if trigger_full_scale_changed:
            self.main_window._trigger_level_percent_changed(
                self.main_window.trigger_level_percent_combo.currentText())
        self.main_window._read_session_from_widgets()
        self.main_window._refresh_current_measurement_view()
        if full_scale_changed_aliases:
            self.main_window._refresh_full_scale_axis_ranges_for_channels(
                list(full_scale_changed_aliases),
                force_auto_y=True,
            )
        self.main_window.statusBar().showMessage("MC Setup applied")


class AcquisitionWorker(QtCore.QObject):
    started = QtCore.Signal(object)
    measurement_ready = QtCore.Signal(object)
    settings_applied = QtCore.Signal(int, object)
    capture_level_applied = QtCore.Signal(int, float)
    status_changed = QtCore.Signal(str)
    error = QtCore.Signal(str)
    finished = QtCore.Signal()

    def __init__(
        self,
        controller: VnaController,
        device_name: str | None,
        display_interval_seconds: float = 0.25,
        average_run: bool = False,
        target_average_count: int | None = None,
        run_id: int = 0,
    ) -> None:
        super().__init__()
        self._controller = controller
        self._device_name = device_name
        self._display_interval_seconds = display_interval_seconds
        self._average_run = average_run
        self._target_average_count = target_average_count
        self._run_id = run_id
        self._settings_sent = False
        self._stop_requested = threading.Event()
        self._backend_started = threading.Event()

    @QtCore.Slot()
    def run(self) -> None:
        last_emit = 0.0
        latest_measurement = None
        emitted_latest = False
        stop_needed = False
        try:
            self.status_changed.emit("State: starting")
            self._controller.set_averaging_enabled(self._average_run)
            if getattr(self._controller, "backend", None).__class__.__name__ == "NetDaqBackend":
                self._controller.backend.set_stop_event(self._stop_requested)
            self._controller.configure(device_name=self._device_name)
            self._set_controller_stop_event(self._stop_requested)
            if self._stop_requested.is_set():
                self._request_controller_stop()
                return
            self._controller.start()
            self._backend_started.set()
            if self._stop_requested.is_set():
                self._request_controller_stop()
                return
            self.started.emit(self._device_name)
            self.status_changed.emit("State: running")
            session = getattr(getattr(self._controller, "state", None), "session", None)
            if session is not None and smart_hit_active(session.acquisition, self._average_run) and session.acquisition.modal.smart_hit_auto_range_enabled:
                level = abs(session.acquisition.trigger.level)
                self.capture_level_applied.emit(self._run_id, level)
                self.status_changed.emit(
                    f"等待首锤：已就绪，独立捕获阈值 {level:.6g} V；模态设置中可调整，首锤后切换为峰值的35%"
                )
            trigger = getattr(getattr(session, "acquisition", None), "trigger", None)
            if (self._average_run and trigger is not None and trigger.enabled
                    and trigger.source != "immediate"
                    and getattr(self._controller, "backend", None).__class__.__name__
                    in {"NetDaqBackend", "ReplayBackend"}):
                self.status_changed.emit(SoftwareTriggerTimeout(
                    trigger.source.rsplit("/", 1)[-1], trigger.level,
                    trigger.timeout_seconds).waiting_message)
            while not self._stop_requested.is_set():
                try:
                    measurement = self._controller.read_and_process()
                except SoftwareTriggerTimeout as exc:
                    if not self._average_run:
                        raise
                    if not self._stop_requested.is_set():
                        self.status_changed.emit(exc.waiting_message)
                    continue
                settings = measurement.metadata.get("smart_hit_auto_range", {})
                if settings.get("state") == "applied" and not self._settings_sent:
                    self.settings_applied.emit(self._run_id, dict(settings))
                    self._settings_sent = True
                latest_measurement = measurement
                now = time.monotonic()
                if now - last_emit >= self._display_interval_seconds:
                    self.measurement_ready.emit(measurement)
                    last_emit = now
                    emitted_latest = True
                else:
                    emitted_latest = False
                if (
                    self._average_run
                    and self._target_average_count is not None
                    and measurement.metadata.get("average_count", 0) >= self._target_average_count
                ):
                    stop_needed = True
                    break
            if latest_measurement is not None and not emitted_latest and not self._stop_requested.is_set():
                self.measurement_ready.emit(latest_measurement)
        except ReplayComplete as exc:
            if latest_measurement is not None and not emitted_latest and not self._stop_requested.is_set():
                self.measurement_ready.emit(latest_measurement)
            self.status_changed.emit(str(exc))
        except Exception as exc:
            if not _expected_acquisition_stop(self._controller, self._stop_requested, exc):
                self.error.emit(str(exc))
        finally:
            append_log("acquisition cleanup: begin")
            try:
                self._controller.stop()
            except Exception as exc:
                append_log(f"acquisition stop failed: {exc!r}")
                if getattr(self._controller, "backend", None).__class__.__name__ == "NetDaqBackend":
                    self.error.emit(str(exc))
            try:
                self._controller.close()
            except Exception as exc:
                append_log(f"acquisition close failed: {exc!r}")
                if getattr(self._controller, "backend", None).__class__.__name__ == "NetDaqBackend":
                    self.error.emit(str(exc))
            try:
                self._set_controller_stop_event(None)
            except Exception:
                pass
            try:
                self._controller.set_averaging_enabled(False)
            finally:
                append_log("acquisition cleanup: end")
                self.finished.emit()

    def request_stop(self) -> None:
        self._stop_requested.set()

    @property
    def stop_event(self) -> threading.Event:
        return self._stop_requested

    def _request_controller_stop(self) -> None:
        try:
            self._controller.request_stop()
        except Exception:
            pass

    def _set_controller_stop_event(self, stop_event: threading.Event | None) -> None:
        setter = getattr(self._controller, "set_stop_event", None)
        if setter is None:
            return
        try:
            setter(stop_event)
        except Exception:
            pass


class ContinuousRecordingWorker(QtCore.QObject):
    started = QtCore.Signal(object)
    preview_ready = QtCore.Signal(object)
    status_changed = QtCore.Signal(str)
    recording_status = QtCore.Signal(object)
    error = QtCore.Signal(str)
    finished = QtCore.Signal()

    def __init__(
        self,
        controller: VnaController,
        device_name: str | None,
        output_dir: str | Path,
        preview_interval_seconds: float = 1.0,
        segment_seconds: float = 600.0,
    ) -> None:
        super().__init__()
        self._controller = controller
        self._device_name = device_name
        self._output_dir = Path(output_dir)
        self._preview_interval_seconds = float(preview_interval_seconds)
        self._segment_seconds = float(segment_seconds)
        self._stop_requested = threading.Event()
        self._backend_started = threading.Event()
        self._writer: ContinuousDatWriter | None = None

    @QtCore.Slot()
    def run(self) -> None:
        last_preview = 0.0
        completed = False
        error_message: str | None = None
        try:
            self.status_changed.emit("State: preparing record")
            self._controller.set_averaging_enabled(False)
            trigger = self._controller.state.session.acquisition.trigger
            trigger.enabled = False
            trigger.source = "immediate"
            if getattr(self._controller, "backend", None).__class__.__name__ == "NetDaqBackend":
                self._controller.backend.set_stop_event(self._stop_requested)
            self._controller.configure(device_name=self._device_name)
            self._set_controller_stop_event(self._stop_requested)
            if self._stop_requested.is_set():
                self._request_controller_stop()
                return
            channel_names = [
                channel.name
                for channel in self._controller.state.session.ai_channels
                if channel.enabled
            ]
            # Start validates the electrical modes and may invalidate a remembered
            # baseline. Capture the final initialization before writing any header.
            self._controller.start()
            self._backend_started.set()
            if self._stop_requested.is_set():
                self._request_controller_stop()
                completed = True
                return
            provenance = getattr(self._controller.backend, "acquisition_provenance", None)
            recording_provenance = provenance() if callable(provenance) else None
            if recording_provenance and recording_provenance.get("dc_removed"):
                if recording_provenance.get("raw_voltage_available"):
                    recording_provenance.update(
                        dc_removed=False, preview_dc_removed=True, stored_data="raw_voltage")
                else:
                    recording_provenance["stored_data"] = "dc_removed_voltage"
            self._writer = ContinuousDatWriter(
                self._output_dir,
                self._controller.state.session,
                device_name=self._device_name,
                channel_names=channel_names,
                software_version=PYTHON_VNA_VERSION,
                segment_seconds=self._segment_seconds,
                storage_format="binary",
                compress_closed_segments=False,
                daq_provenance=recording_provenance,
            )
            self._writer.start()
            if self._stop_requested.is_set():
                self._request_controller_stop()
                completed = True
                return
            self.started.emit(self._device_name)
            self.status_changed.emit("State: recording")
            while not self._stop_requested.is_set():
                read = getattr(self._controller, "read_acquisition_frame", self._controller.backend.read_frame)
                frame = read()
                if not self._writer.channel_names and frame.channel_names:
                    self._writer.channel_names = list(frame.channel_names)
                recorded_frame = frame
                if frame.raw_data is not None:
                    from dataclasses import replace

                    recorded_frame = replace(
                        frame, data=frame.raw_data, raw_data=None,
                        metadata={**frame.metadata, "dc_removed": False})
                status = self._writer.write_frame(recorded_frame)
                self.recording_status.emit(status)
                now = time.monotonic()
                if now - last_preview >= self._preview_interval_seconds:
                    self.preview_ready.emit(self._preview_measurement(frame, status))
                    last_preview = now
            completed = True
        except ReplayComplete:
            completed = True
            self.status_changed.emit("离线回放结束，记录已保存")
        except Exception as exc:
            if _expected_acquisition_stop(self._controller, self._stop_requested, exc):
                completed = True
                error_message = None
            else:
                error_message = str(exc)
                self.error.emit(error_message)
        finally:
            append_log("recording cleanup: begin")
            try:
                self._controller.stop()
            except Exception as exc:
                append_log(f"recording stop failed: {exc!r}")
                if getattr(self._controller, "backend", None).__class__.__name__ == "NetDaqBackend":
                    error_message = str(exc)
                    completed = False
                    self.error.emit(error_message)
            try:
                self._controller.close()
            except Exception as exc:
                append_log(f"recording close failed: {exc!r}")
                if getattr(self._controller, "backend", None).__class__.__name__ == "NetDaqBackend":
                    error_message = str(exc)
                    completed = False
                    self.error.emit(error_message)
            try:
                if self._writer is not None:
                    self._writer.close(completed=completed, error=error_message)
            except Exception as exc:
                self.error.emit(f"Recording close failed: {exc}")
            try:
                self._set_controller_stop_event(None)
            except Exception:
                pass
            try:
                self._controller.set_averaging_enabled(False)
            finally:
                append_log("recording cleanup: end")
                self.finished.emit()

    def request_stop(self) -> None:
        self._stop_requested.set()

    @property
    def stop_event(self) -> threading.Event:
        return self._stop_requested

    def _request_controller_stop(self) -> None:
        try:
            self._controller.request_stop()
        except Exception:
            pass

    def _set_controller_stop_event(self, stop_event: threading.Event | None) -> None:
        setter = getattr(self._controller, "set_stop_event", None)
        if setter is None:
            return
        try:
            setter(stop_event)
        except Exception:
            pass

    @staticmethod
    def _preview_measurement(frame, status: RecordingStatus) -> MeasurementSet:
        return MeasurementSet(
            sample_rate=frame.sample_rate,
            time_data={
                "t": frame.timestamps,
                "channels": {
                    name: frame.data[index].copy()
                    for index, name in enumerate(frame.channel_names)
                },
            },
            spectra={"f": np.array([], dtype=float), "fft": {}, "autospectrum": {}},
            frf={},
            coherence={},
            cross_spectra={},
            correlations={},
            impulse_responses={},
            metadata={
                "frame_index": frame.frame_index,
                "recording_preview": True,
                "recording_elapsed_seconds": status.elapsed_seconds,
                "recording_total_samples": status.total_samples,
                "recording_segment_index": status.segment_index,
                "recording_output_dir": str(status.output_dir),
                **({"daq_backend": frame.metadata["backend"], "daq_provenance": dict(frame.metadata)}
                   if frame.metadata.get("backend") in {"netdaq", "replay"} else {}),
            },
        )


class DeviceRefreshWorker(QtCore.QObject):
    devices_ready = QtCore.Signal(object)
    error = QtCore.Signal(str)
    finished = QtCore.Signal()

    def __init__(self, controller: VnaController, *, automatic: bool = False) -> None:
        super().__init__()
        self._controller = controller
        self._automatic = automatic

    @QtCore.Slot()
    def run(self) -> None:
        try:
            append_log("device refresh worker: begin")
            if self._automatic:
                self.devices_ready.emit(discover_hardware())
            elif self._controller.backend.__class__.__name__ == "NIDaqBackend":
                self.devices_ready.emit(probe_ni_devices_subprocess())
            else:
                self.devices_ready.emit(self._controller.list_devices())
        except Exception as exc:
            self.error.emit(str(exc))
        finally:
            append_log("device refresh worker: end")
            self.finished.emit()


class StartupSessionWorker(QtCore.QObject):
    session_ready = QtCore.Signal(object)
    skipped = QtCore.Signal(str)
    error = QtCore.Signal(str)
    finished = QtCore.Signal()

    def __init__(self, path: Path, *, config_path: Path | None = None) -> None:
        super().__init__()
        self._path = Path(path)
        self._config_path = config_path

    @QtCore.Slot()
    def run(self) -> None:
        try:
            append_log(f"startup session worker: begin {self._path}")
            if not self._path.exists():
                self.skipped.emit(f"未找到默认设置：{self._path}")
                return
            imported = load_legacy_vna(self._path)
            if (self._config_path is not None and self._config_path.exists()
                    and self._config_path.stat().st_mtime_ns >= self._path.stat().st_mtime_ns):
                # Legacy VNA fields cannot represent every USB clock and software-DC setting.
                imported.config = load_saved_session_json(self._config_path).config
            self.session_ready.emit(imported)
        except Exception as exc:
            self.error.emit(str(exc))
        finally:
            append_log("startup session worker: end")
            self.finished.emit()


class MainWindow(QtWidgets.QMainWindow):
    DEFAULT_IEPE_CURRENT_MA = 2.1
    DEFAULT_EU_PER_VOLT = 1.0
    DEFAULT_ENGINEERING_UNIT = "m/s^2"
    CHANNEL_COUPLING_OPTIONS = ["ac", "dc", "bias"]
    CHANNEL_PER_EU_OPTIONS = ["Off", "/Volt", "/mV", "/uV", "/kV"]
    PROCESSING_WINDOW_LABELS = {
        "boxcar": "Boxcar",
        "hanning": "Hanning",
        "flattop": "FlatTop",
        "flat301": "Flat301",
        "flat201": "Flat201",
        "potter210": "Potter210",
        "potter310": "Potter310",
        "hamming": "Hamming",
        "blackman": "Blackman",
        "exact_blackman": "Exact-Bl",
        "blackman_harris_61": "BHarris61",
        "blackman_harris_67": "BHarris67",
        "blackman_harris_74": "BHarris74",
        "blackman_harris_92": "BHarris92",
        "modal_box_exp_0_1": "Box_Exp.1",
        "modal_box_exp_0_01": "Box_Exp.01",
        "modal_force20_exp_0_1": "F20_Exp.1",
        "modal_force20_exp_0_01": "F20_Exp.01",
        "modal_user": "User Modal",
    }
    BANDWIDTH_OPTIONS_HZ = {
        "BW=0.39KHz": 390.625,
        "BW=0.50KHz": 500.0,
        "BW=0.64KHz": 640.0,
        "BW=1.0KHz": 1000.0,
        "BW=2.0KHz": 2000.0,
        "BW=5.0KHz": 5000.0,
        "BW=10.0KHz": 10000.0,
    }
    TRIGGER_MODE_OPTIONS = [
        "Off (Free Run)",
        "Every Frame",
        "1st Frame",
        "Manual Arm",
        "1st-Manual Arm",
    ]

    @classmethod
    def _processing_window_label(cls, value: str) -> str:
        return cls.PROCESSING_WINDOW_LABELS.get(value, "Boxcar")

    @classmethod
    def _processing_window_value(cls, label: str) -> str:
        normalized = label.strip().lower()
        for value, known_label in cls.PROCESSING_WINDOW_LABELS.items():
            if known_label.lower() == normalized:
                return value
        return "boxcar"
    TRIGGER_MODE_LABELS = {
        "Off (Free Run)": "自由运行",
        "Every Frame": "每帧触发",
        "1st Frame": "首帧触发",
        "Manual Arm": "手动预备",
        "1st-Manual Arm": "首帧手动",
    }
    REJECT_MODE_ITEMS = [
        ("不剔除", "No Reject"),
        ("过载剔除", "Overload Reject"),
        ("双击剔除", "Double Hit Reject"),
        ("全部剔除", "Both Reject"),
    ]
    OVERLAP_MODE_ITEMS = [
        ("无重叠", 0),
        ("50%重叠", 50),
        ("最大重叠", 100),
    ]
    AVERAGE_MODE_ITEMS = [
        ("线性平均", "linear"),
        ("指数平均", "exponential"),
        ("峰值保持", "peak"),
        ("不平均", "off"),
    ]
    TOP_SETUP_TITLES = {
        "Setup": "设置",
        "Excitation": "激励设置",
        "Modal": "模态设置",
        "Display": "显示设置",
    }
    TRIGGER_LEVEL_PERCENT_VALUES = [
        round(abs(level * 100.0 * np.sqrt(2.0) / (32.0 / 2.0)), 6)
        for level in range(
            round(0.7 * 32.0 / (2.0 * np.sqrt(2.0))),
            -1,
            -1,
        )
    ]
    TRIGGER_LEVEL_PERCENT_OPTIONS = [
        f"{int(round(value))}%" for value in TRIGGER_LEVEL_PERCENT_VALUES
    ]
    TRACE_COLORS = list(SHARED_DARK_TRACE_COLORS)
    LIGHT_TRACE_COLORS = list(SHARED_LIGHT_TRACE_COLORS)
    UI_THEMES = {name: dict(tokens) for name, tokens in SHARED_UI_THEMES.items()}

    CHANNEL_FULL_SCALE_OPTIONS = list(HAMMER_FULL_SCALE_STEPS)
    DISPLAY_MODE_ITEMS = [
        ("y(t)", "time"),
        ("aspec", "autospectrum"),
        ("CumPSD", "cumulative_psd"),
        ("xfer", "frf"),
        ("coh", "coherence"),
        ("地基振动", "foundation_vibration"),
        ("动刚度", "dynamic_stiffness"),
    ]
    ADVANCED_DISPLAY_MODE_ITEMS = [
        ("cspec", "cross_spectrum"),
        ("acor", "auto_correlation"),
        ("ccor", "cross_correlation"),
        ("impulse", "impulse_response"),
        ("fft", "fft"),
    ]
    VALUE_MODE_ITEMS = {
        "time": [("real", "real"), ("mag", "mag"), ("imag", "imag")],
        "autospectrum": [
            ("dB rms", "dB"),
            ("dB rms/rt(Hz)", "dB_per_sqrt_hz"),
            ("rms", "linear"),
            ("rms^2", "power"),
            ("rms/rt(Hz)", "linear_per_sqrt_hz"),
            ("rms^2/Hz", "power_per_hz"),
            ("pk", "pk"),
            ("p-p", "p2p"),
            ("Log rms", "log_linear"),
            ("Log rms^2", "log_power"),
            ("Log rms/rt(Hz)", "log_linear_per_sqrt_hz"),
            ("Log rms^2/Hz", "log_power_per_hz"),
            ("Log pk", "log_pk"),
            ("Log p-p", "log_p2p"),
        ],
        "cumulative_psd": [("3 sigma", "3sigma")],
        "frf": [
            ("real", "real"),
            ("mag", "mag"),
            ("imag", "imag"),
            ("dB", "dB"),
            ("log mag", "log_mag"),
            ("phase", "phase"),
            ("phase u", "phase_u"),
            ("nyquist", "nyquist"),
        ],
        "coherence": [("mag", "mag")],
        "foundation_vibration": [("um/s", "velocity_rms")],
        "dynamic_stiffness": [("N/m", "stiffness")],
        "advanced": ADVANCED_DISPLAY_MODE_ITEMS,
        "cross_spectrum": [
            ("real", "real"),
            ("mag", "mag"),
            ("imag", "imag"),
            ("dB", "dB"),
            ("log mag", "log_mag"),
            ("phase", "phase"),
            ("phase u", "phase_u"),
            ("nyquist", "nyquist"),
        ],
        "auto_correlation": [("real", "real"), ("mag", "mag"), ("imag", "imag")],
        "cross_correlation": [("real", "real"), ("mag", "mag"), ("imag", "imag")],
        "impulse_response": [("real", "real"), ("mag", "mag"), ("imag", "imag")],
        "fft": [("real", "real"), ("mag", "mag"), ("imag", "imag"), ("dB", "dB")],
    }

    def __init__(self, controller: VnaController, session: SessionConfig | None = None):
        super().__init__()
        icon_path = resource_path("assets/python_vna_icon.ico")
        if icon_path.exists():
            self.setWindowIcon(QtGui.QIcon(str(icon_path)))
        self.controller = controller
        self.session = session or default_session_config()
        self._close_confirmed = False
        self._update_exit_requested = False
        self._tray_icon: QtWidgets.QSystemTrayIcon | None = None
        self._last_plot_cache: dict[str, dict[str, tuple[np.ndarray, np.ndarray]]] = {}
        self._stored_overlays: dict[str, deque[_OverlaySnapshot]] = {
            "top": deque(maxlen=6),
            "bottom": deque(maxlen=6),
        }
        self._preferred_trace_checks: dict[str, set[str] | None] = {"top": None, "bottom": None}
        self._trace_checks_user_modified: dict[str, bool] = {"top": False, "bottom": False}
        self._cursor_enabled = True
        self._markers_enabled = False
        self._manual_x_ranges: dict[str, tuple[float, float] | None] = {
            "top": None,
            "bottom": None,
        }
        self._manual_y_ranges: dict[str, tuple[float, float] | None] = {
            "top": None,
            "bottom": None,
        }
        self._marker_positions: dict[str, list[float | None]] = {
            "top": [None, None],
            "bottom": [None, None],
        }
        self._mark_enabled: dict[str, bool] = {"top": False, "bottom": False}
        self._cursor_positions: dict[str, tuple[float, float] | None] = {
            "top": None,
            "bottom": None,
        }
        self._data_tip_enabled = False
        self._data_tip_items: dict[str, list[dict[str, object]]] = {"top": [], "bottom": []}
        self._suppress_next_plot_context_menu = False
        self._marker_next_index: dict[str, int] = {"top": 0, "bottom": 0}
        self._active_marker_index: dict[str, int] = {"top": 0, "bottom": 0}
        self._marker_lines: dict[str, list[pg.InfiniteLine]] = {"top": [], "bottom": []}
        self._marker_points: dict[str, list[pg.ScatterPlotItem]] = {"top": [], "bottom": []}
        self._marker_texts: dict[str, list[pg.TextItem]] = {"top": [], "bottom": []}
        self._cursor_lines: dict[str, pg.InfiniteLine | None] = {"top": None, "bottom": None}
        self._cursor_points: dict[str, pg.ScatterPlotItem | None] = {"top": None, "bottom": None}
        self._cursor_texts: dict[str, pg.TextItem | None] = {"top": None, "bottom": None}
        self._marker_history_points: dict[str, list[pg.ScatterPlotItem]] = {"top": [], "bottom": []}
        self._marker_history_texts: dict[str, list[pg.TextItem]] = {"top": [], "bottom": []}
        self._marker_dragging_key: str | None = None
        self._active_trace_names: dict[str, str | None] = {"top": None, "bottom": None}
        self._active_plot_key = "top"
        self._plot_curve_items: dict[str, dict[str, object]] = {"top": {}, "bottom": {}}
        self._plot_curve_colors: dict[str, dict[str, str]] = {"top": {}, "bottom": {}}
        self._plot_overlay_items: dict[str, list[object]] = {"top": [], "bottom": []}
        self._plot_legend_entries: dict[str, tuple[tuple[str, str], ...]] = {
            "top": (),
            "bottom": (),
        }
        self._axis_scaling_key: str | None = None
        self._axis_history_suspended = False
        self._axis_range_history: dict[str, deque[tuple[tuple[float, float], tuple[float, float]]]] = {
            "top": deque(maxlen=5),
            "bottom": deque(maxlen=5),
        }
        self._last_view_ranges: dict[str, tuple[tuple[float, float], tuple[float, float]] | None] = {
            "top": None,
            "bottom": None,
        }
        self._auto_y_follow_visible_x: dict[str, bool] = {"top": True, "bottom": True}
        self._channel_full_scale_focus: dict[str, str | None] = {"top": None, "bottom": None}
        self._channel_editor_loading = False
        self._pending_display_range_channels: set[str] = set()
        self._controls_visible = True
        self._controls_last_sizes = [320, 880]
        self._left_panel_mode = "controls"
        self._condition_loading = False
        self._condition_edit_dirty = False
        self._condition_preview_dirty = False
        self._last_vna_directory = Path.cwd()
        self._last_export_directory = Path.cwd()
        self._last_recording_parent_directory = Path.cwd()
        self._current_source_path: Path | None = None
        self._ui_settings_path = self._default_ui_settings_path()
        self._theme_name = self._load_theme_preference()
        self._detached_plot_window = DetachedPlotWindow(self, self._show_status_message)
        self.top_display_strip_combo = QtWidgets.QComboBox()
        self.bottom_display_strip_combo = QtWidgets.QComboBox()
        self.top_value_strip_combo = QtWidgets.QComboBox()
        self.bottom_value_strip_combo = QtWidgets.QComboBox()
        self.top_trace_strip_combo = QtWidgets.QComboBox()
        self.bottom_trace_strip_combo = QtWidgets.QComboBox()
        self._acquisition_thread: QtCore.QThread | None = None
        self._acquisition_worker: AcquisitionWorker | None = None
        self._acquisition_stop_event: threading.Event | None = None
        self._recording_thread: QtCore.QThread | None = None
        self._recording_worker: ContinuousRecordingWorker | None = None
        self._recording_stop_event: threading.Event | None = None
        self._recording_output_dir: Path | None = None
        self._device_refresh_thread: QtCore.QThread | None = None
        self._device_refresh_worker: DeviceRefreshWorker | None = None
        self._pending_acquisition_request: str | None = None
        self._pending_hardware_snapshot = None
        self._pending_device_list = None
        self._device_refresh_control_state = None
        self._hardware_session_cache = {}
        self._auto_hardware_presence = None
        self._startup_session_thread: QtCore.QThread | None = None
        self._startup_session_worker: StartupSessionWorker | None = None
        self._analysis_viewer = None
        self._pending_measurement = None
        self._plot_update_scheduled = False
        self._stop_requested_for_current_run = False
        self._build_ui()
        self._build_menus()
        self._apply_legacy_theme()
        self._refresh_toolbar_size()
        self._apply_backend_sensor_defaults()
        self._load_session_to_widgets()
        self._refresh_condition_panel()
        self._update_window_title()
        self._apply_netdaq_limits()

        self.device_status_light = QtWidgets.QLabel()
        self.device_status_light.setFixedSize(12, 12)
        self.device_status_label = QtWidgets.QLabel()
        self.statusBar().addPermanentWidget(self.device_status_light)
        self.statusBar().addPermanentWidget(self.device_status_label)
        self._set_device_connected(False)
        self._device_poll_timer = QtCore.QTimer(self)
        self._device_poll_timer.setInterval(5000)
        self._device_poll_timer.timeout.connect(self._poll_device_connection)
        self._device_poll_timer.start()

    def _set_device_connected(self, connected: bool) -> None:
        if not hasattr(self, "device_status_light"):
            return
        hardware = self.controller.backend.__class__.__name__ in {"NIDaqBackend", "NetDaqBackend"}
        connected = bool(connected and hardware)
        if not connected:
            reset = getattr(self.controller.backend, "reset_dc_baselines", None)
            if callable(reset):
                reset()
        self.device_status_light.setProperty("connected", connected)
        color = "#16803c" if connected else "#d32f2f"
        self.device_status_light.setStyleSheet(
            f"background-color: {color}; border: 1px solid {color}; border-radius: 6px;"
        )
        self.device_status_label.setText(
            "设备已连接" if connected else ("设备未连接" if hardware else "模拟模式")
        )
        self.device_status_label.setToolTip(
            "空闲时每 5 秒检查设备；自动识别 USB 仅枚举 VID/PID，不读取或改写电气模式。"
            "采集时根据数据和错误更新状态。绿色不代表型号、配置和标定已经验证；采集前另行校验。"
        )

    def _poll_device_connection(self) -> None:
        if (self._acquisition_thread is not None or self._recording_thread is not None
                or self._startup_session_thread is not None or self._close_confirmed
                or self._pending_acquisition_request is not None
                or QtWidgets.QApplication.activeModalWidget() is not None
                or QtWidgets.QApplication.activePopupWidget() is not None):
            return
        if self.controller.backend.__class__.__name__ not in {"NIDaqBackend", "NetDaqBackend"}:
            self._set_device_connected(False)
            return
        if getattr(self.controller.backend, "stop_uncertain", False):
            self._set_device_connected(False)
            return
        self.refresh_devices_async(connection_only=True)

    def _show_status_message(self, message: str) -> None:
        self.statusBar().showMessage(message)

    def _ensure_real_filesystem_path(self, path: str | Path, *, operation: str) -> bool:
        archive_path = archive_member_container(path)
        if archive_path is None:
            return True
        message = (
            f"不能直接{operation}压缩包内部的文件：\n{path}\n\n"
            f"请先把 {archive_path.name} 解压到普通文件夹，再从解压后的文件夹{operation}。"
        )
        QtWidgets.QMessageBox.warning(self, "压缩包路径不可用", message)
        self.statusBar().showMessage(f"请先解压 {archive_path.name} 后再{operation}")
        if archive_path.parent != archive_path:
            self._last_vna_directory = archive_path.parent
        return False

    @classmethod
    def _default_ui_settings_path(cls) -> Path:
        override = os.environ.get("PYTHON_VNA_UI_SETTINGS")
        if override:
            return Path(override)
        return Path.home() / ".python_vna" / "ui_settings.json"

    def _load_theme_preference(self) -> str:
        try:
            payload = json.loads(self._ui_settings_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            return "dark"
        theme = str(payload.get("theme", "dark")).lower() if isinstance(payload, dict) else "dark"
        return theme if theme in self.UI_THEMES else "dark"

    def _save_theme_preference(self) -> None:
        try:
            try:
                payload = json.loads(self._ui_settings_path.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                payload = {}
            if not isinstance(payload, dict):
                payload = {}
            payload["theme"] = self._theme_name
            self._ui_settings_path.parent.mkdir(parents=True, exist_ok=True)
            self._ui_settings_path.write_text(
                json.dumps(payload, indent=2),
                encoding="utf-8",
            )
        except OSError:
            self.statusBar().showMessage("Theme preference could not be saved")

    def _theme(self) -> dict[str, object]:
        mode = self._theme_name if self._theme_name in self.UI_THEMES else "dark"
        return resolve_theme(self.UI_THEMES.get(mode, self.UI_THEMES["dark"]), mode=mode)

    @classmethod
    def trace_colors_for_theme(cls, theme: dict[str, object]) -> list[str]:
        return shared_trace_colors_for_theme(theme)

    def _trace_colors(self) -> list[str]:
        return self.trace_colors_for_theme(self._theme())

    def _color_for_trace(self, name: object, colors: list[str] | None = None) -> str:
        palette = list(colors) if colors is not None else self._trace_colors()
        return color_for_trace_name(name, palette)

    def _color_map_for_traces(self, names: list[object] | tuple[object, ...] | set[object], colors: list[str] | None = None) -> dict[str, str]:
        palette = list(colors) if colors is not None else self._trace_colors()
        return color_map_for_trace_names(names, palette)

    @staticmethod
    def _theme_stylesheet(template: str, theme: dict[str, object]) -> str:
        stylesheet = template
        for key, value in theme.items():
            if isinstance(value, tuple):
                continue
            stylesheet = stylesheet.replace(f"@{key}@", str(value))
        return stylesheet

    def _set_theme(self, theme_name: str, persist: bool = True) -> None:
        normalized = theme_name if theme_name in self.UI_THEMES else "dark"
        self._theme_name = normalized
        self._apply_legacy_theme()
        if hasattr(self, "light_theme_action"):
            self.light_theme_action.blockSignals(True)
            self.light_theme_action.setChecked(normalized == "light")
            self.light_theme_action.blockSignals(False)
        if persist:
            self._save_theme_preference()
        self.statusBar().showMessage(f"{normalized.title()} theme active")

    def _toggle_light_theme(self, enabled: bool) -> None:
        self._set_theme("light" if enabled else "dark")

    def _apply_legacy_theme(self) -> None:
        theme = self._theme()
        self.setStyleSheet(build_acquisition_stylesheet(theme))
        self._apply_theme_to_child_widgets()

    def _apply_theme_to_child_widgets(self) -> None:
        theme = self._theme()
        if hasattr(self, "left_panel"):
            self.left_panel.setStyleSheet(self._legacy_left_panel_stylesheet(theme))
        for panel_name in ("controls_panel", "condition_panel"):
            panel = getattr(self, panel_name, None)
            if panel is not None:
                panel.setStyleSheet(self._legacy_left_panel_stylesheet(theme))
        if hasattr(self, "right_panel"):
            self.right_panel.setStyleSheet(self._plot_workspace_stylesheet(theme))
        if hasattr(self, "toolbar_container"):
            self.toolbar_container.setStyleSheet(self._toolbar_stylesheet(theme))
        if hasattr(self, "average_progress"):
            self.average_progress.setStyleSheet(
                f"QProgressBar {{ background: {theme['panel_bg']}; color: {theme['text']}; "
                f"border: 1px solid {theme['accent']}; border-radius: 3px; "
                "font-size: 9pt; font-weight: 700; text-align: center; padding: 0px 4px; } "
                f"QProgressBar::chunk {{ background: {theme['accent_soft']}; border-radius: 3px; }}"
            )
            self._position_average_progress()
        for panel_name in ("upper_axis_panel", "lower_axis_panel"):
            panel = getattr(self, panel_name, None)
            if panel is not None:
                panel.setStyleSheet(self._axis_control_panel_stylesheet(theme))
        for trace_list in (
            getattr(self, "top_trace_list", None),
            getattr(self, "bottom_trace_list", None),
        ):
            if trace_list is not None:
                trace_list.setStyleSheet(self._trace_list_stylesheet(theme))
        trigger_panel = getattr(self, "trigger_panel", None)
        if trigger_panel is not None:
            trigger_panel.setStyleSheet(self._legacy_trigger_panel_stylesheet(theme))
        for plot in (getattr(self, "top_plot", None), getattr(self, "bottom_plot", None)):
            if plot is not None:
                self._apply_plot_theme(plot, theme)
        if hasattr(self, "_cursor_lines"):
            self._apply_cursor_theme()
        for items in self._plot_overlay_items.values():
            for item in items:
                item.setPen(self._overlay_pen(item.property("overlayTrace")))
        detached = getattr(self, "_detached_plot_window", None)
        if detached is not None:
            detached.apply_theme(theme)
        analysis_viewer = getattr(self, "_analysis_viewer", None)
        if analysis_viewer is not None:
            analysis_viewer.apply_theme(theme)

    @staticmethod
    def _plot_workspace_stylesheet(theme: dict[str, object]) -> str:
        return (
            f"#plotWorkspace {{ background: {theme['plot_workspace_bg']}; }} "
            f"#plotWorkspace QLabel {{ color: {theme['label_text']}; }}"
        )

    @staticmethod
    def _toolbar_stylesheet(theme: dict[str, object]) -> str:
        return (
            f"#topToolbar {{ background: {theme['panel_bg']}; border: 1px solid {theme['border']}; "
            f"border-radius: 7px; }} "
            f"#topToolbar QLabel {{ color: {theme['label_text']}; font-weight: 600; }} "
            "#topToolbar QPushButton, #topToolbar QToolButton { border-radius: 5px; min-height: 22px; "
            "font-size: 8pt; padding: 2px 8px; } "
            f"#topToolbar QFrame#toolbarDivider {{ background: {theme['border']}; max-width: 1px; min-width: 1px; margin: 4px 3px; }}"
        )

    @staticmethod
    def _trace_list_stylesheet(theme: dict[str, object]) -> str:
        return (
            f"QListWidget {{ background: {theme['table_bg']}; color: {theme['label_text']}; font-weight: 600; "
            f"border: 1px solid {theme['border']}; border-radius: 5px; }} "
            "QListWidget::item { min-height: 20px; padding: 1px 2px; } "
            f"QListWidget::item:selected {{ background: {theme['cell_bg']}; color: {theme['text']}; }} "
            "QListWidget::indicator { width: 14px; height: 14px; } "
            f"QListWidget::indicator:unchecked {{ border: 1px solid {theme['control_border']}; background: {theme['menu_bg']}; border-radius: 3px; }} "
            f"QListWidget::indicator:checked {{ border: 1px solid {theme['axis']}; background: {theme['accent_alt']}; border-radius: 3px; }}"
        )

    @staticmethod
    def _axis_control_panel_stylesheet(theme: dict[str, object]) -> str:
        return (
            f"QWidget {{ background: {theme['window_bg']}; }} "
            f"QComboBox {{ background: {theme.get('control_bg', theme['panel_bg_alt'])}; color: {theme['text']}; padding: 2px 16px 2px 4px; "
            f"border: 1px solid {theme['control_border']}; border-radius: 4px; font-size: 8pt; min-height: 20px; }} "
            f"QComboBox:focus {{ border: 1px solid {theme['accent']}; }} "
            f"QLabel#vnaControlLabel {{ background: {theme['cell_bg']}; color: {theme['label_text']}; padding: 2px 4px; font-weight: 600; border-radius: 4px; font-size: 8pt; }} "
            f"QLabel#vnaPanelTitle {{ color: {theme['accent']}; font-weight: 700; font-size: 8.5pt; }} "
            f"QLabel#vnaMiniLabel {{ color: {theme['text']}; background: {theme['panel_bg_alt']}; padding: 2px 4px; font-weight: 600; border-radius: 4px; font-size: 8pt; }}"
        )

    @staticmethod
    def _apply_plot_theme(plot, theme: dict[str, object]) -> None:
        plot.setBackground(str(theme["plot_bg"]))
        plot.showGrid(x=True, y=True, alpha=float(theme["grid_alpha"]))
        legend = plot.plotItem.legend
        if legend is not None:
            legend.setBrush(pg.mkBrush(*theme["legend_bg"]))
            legend.setPen(
                pg.mkPen(str(theme.get("legend_border", theme["legend_text"])), width=0.8)
            )
            legend.opts["labelTextColor"] = str(theme["legend_text"])
            for _sample, label in legend.items:
                label.setText(label.text, color=str(theme["legend_text"]))
        for axis_name in ("left", "bottom"):
            axis = plot.getAxis(axis_name)
            axis.setPen(pg.mkPen(str(theme["axis"])))
            axis.setTextPen(pg.mkPen(str(theme["axis"])))
        plot.getPlotItem().titleLabel.item.setDefaultTextColor(QtGui.QColor(str(theme["axis"])))

    def _update_window_title(self) -> None:
        backend = self.controller.backend
        backend_type = backend.__class__.__name__
        product = self.device_combo.currentData(QtCore.Qt.UserRole + 1) or ""
        if backend_type == "NetDaqBackend":
            product = (backend.profile.model if backend.profile else
                       "USB2404（待配置）" if backend.settings.transport == "usb" else "NetDAQ（待配置）")
        elif backend_type == "NIDaqBackend" and not product:
            product = "NI-DAQmx"
        elif backend_type == "SimulatedDaqBackend":
            product = "模拟设备"
        elif backend_type == "ReplayBackend":
            product = "离线回放"
        title = "VNA"
        if product:
            title += f" - {product}"
        device_name = self.device_combo.currentData()
        if device_name:
            title += f" ({device_name})"
        if self._current_source_path is not None:
            title = f"{title} - {self._current_source_path.name}"
        self.setWindowTitle(title)

    def _screen_available_geometry(self) -> QtCore.QRect:
        screen = self.screen() or QtWidgets.QApplication.primaryScreen()
        if screen is None:
            return QtCore.QRect(0, 0, 1180, 760)
        return screen.availableGeometry()

    def _apply_adaptive_window_size(self) -> None:
        available = self._screen_available_geometry()
        available_width = max(640, int(available.width()))
        available_height = max(480, int(available.height()))
        target_width = min(1180, max(720, int(available_width * 0.92)))
        target_height = min(760, max(520, int(available_height * 0.88)))
        minimum_width = min(target_width, max(700, int(available_width * 0.74)))
        minimum_height = min(target_height, max(460, int(available_height * 0.70)))
        self._adaptive_plot_min_height = max(150, min(240, int(target_height * 0.27)))
        self.setMinimumSize(minimum_width, minimum_height)
        self.resize(target_width, target_height)
        self.move(
            available.x() + max(0, (available_width - target_width) // 2),
            available.y() + max(0, (available_height - target_height) // 2),
        )

    def _build_ui(self) -> None:
        self.setWindowTitle("VNA")
        self._apply_adaptive_window_size()

        central = QtWidgets.QWidget(self)
        self.setCentralWidget(central)
        layout = QtWidgets.QVBoxLayout(central)
        self.main_splitter = QtWidgets.QSplitter(QtCore.Qt.Horizontal, central)
        layout.addWidget(self.main_splitter)

        self._build_session_tab()
        self.controls_panel = self._build_legacy_left_panel()
        self.condition_panel = self._build_condition_panel()
        self.left_panel = QtWidgets.QStackedWidget()
        self.left_panel.setObjectName("legacyLeftPanel")
        self.left_panel.addWidget(self.controls_panel)
        self.left_panel.addWidget(self.condition_panel)
        self.left_panel.setCurrentWidget(self.controls_panel)
        self.left_panel.setMinimumWidth(380)
        self.left_panel.setMaximumWidth(460)
        self.main_splitter.addWidget(self.left_panel)

        right_panel = QtWidgets.QWidget()
        self.right_panel = right_panel
        right_panel.setObjectName("plotWorkspace")
        right_panel.setStyleSheet(self._plot_workspace_stylesheet(self._theme()))
        right_layout = QtWidgets.QVBoxLayout(right_panel)
        right_layout.setContentsMargins(8, 8, 8, 8)
        right_layout.setSpacing(8)
        right_layout.addWidget(self._build_toolbar())
        self._build_top_control_strip()

        self.top_plot = self._create_vna_plot("Upper", "top")
        self.bottom_plot = self._create_vna_plot("Lower", "bottom")

        plot_splitter = QtWidgets.QSplitter(QtCore.Qt.Vertical, right_panel)
        plot_splitter.setChildrenCollapsible(False)
        plot_splitter.addWidget(self._build_plot_section("Upper", self.top_plot))
        plot_splitter.addWidget(self._build_plot_section("Lower", self.bottom_plot))
        plot_splitter.setStretchFactor(0, 1)
        plot_splitter.setStretchFactor(1, 1)
        plot_splitter.setSizes([340, 340])
        right_layout.addWidget(plot_splitter, 1)
        self.main_splitter.addWidget(right_panel)
        self.main_splitter.setStretchFactor(0, 0)
        self.main_splitter.setStretchFactor(1, 1)
        self.main_splitter.setSizes(self._controls_last_sizes)

        self._create_marker_lines(self.top_plot, "top")
        self._create_marker_lines(self.bottom_plot, "bottom")
        self._create_marker_points(self.top_plot, "top")
        self._create_marker_points(self.bottom_plot, "bottom")
        self._create_cursor_items(self.top_plot, "top")
        self._create_cursor_items(self.bottom_plot, "bottom")
        self._attach_cursor_tracking(self.top_plot, "top")
        self._attach_cursor_tracking(self.bottom_plot, "bottom")
        self._attach_marker_tracking(self.top_plot, "top")
        self._attach_marker_tracking(self.bottom_plot, "bottom")
        self._attach_axis_history(self.top_plot, "top")
        self._attach_axis_history(self.bottom_plot, "bottom")
        self._attach_dynamic_y_scaling(self.top_plot, "top")
        self._attach_dynamic_y_scaling(self.bottom_plot, "bottom")
        self.average_progress = QtWidgets.QProgressBar(self.menuBar())
        self.average_progress.resize(220, 22)
        self.average_progress.setTextVisible(True)
        self.average_progress.setToolTip("仅计入有效平均的帧；暂存和剔除不增加次数。")
        self._average_progress_count = 0
        self._average_progress_target = 0
        self.average_progress.hide()
        for widget in (self.menuBar(), self.avg_button, self.toolbar_container):
            widget.installEventFilter(self)
        self.statusBar().showMessage("就绪")

    def _create_vna_plot(self, title: str, key: str):
        view_box = VnaViewBox(
            on_left_drag=lambda scene_pos, plot_key=key: self._move_cursor_from_scene_pos(plot_key, scene_pos),
            on_right_drag_zoom=lambda start, stop, plot_key=key: self._zoom_plot_to_view_rect(
                plot_key,
                start,
                stop,
            ),
        )
        plot_item = pg.PlotItem(
            title=title,
            viewBox=view_box,
            axisItems={
                "bottom": VnaAxisItem(orientation="bottom"),
                "left": VnaAxisItem(orientation="left"),
            },
        )
        plot = pg.PlotWidget(plotItem=plot_item)
        theme = self._theme()
        legend = plot.addLegend(
            offset=(3, 2),
            brush=pg.mkBrush(*theme["legend_bg"]),
            pen=pg.mkPen(str(theme.get("legend_border", theme["legend_text"])), width=0.8),
            labelTextColor=str(theme["legend_text"]),
            labelTextSize="8pt",
            colCount=4,
            horSpacing=4,
            verSpacing=-2,
            sampleType=CompactLegendSample,
        )
        legend.setZValue(LEGEND_Z)
        plot.setBackground(str(theme["plot_bg"]))
        plot.showGrid(x=True, y=True, alpha=float(theme["grid_alpha"]))
        plot.setMinimumHeight(getattr(self, "_adaptive_plot_min_height", 220))
        plot.setDownsampling(auto=True, mode="peak")
        plot.setClipToView(True)
        plot.getPlotItem().setMenuEnabled(False)
        plot.getPlotItem().titleLabel.item.setDefaultTextColor(QtGui.QColor(str(theme["axis"])))
        for axis_name in ("left", "bottom"):
            axis = plot.getAxis(axis_name)
            axis.setPen(pg.mkPen(str(theme["axis"])))
            axis.setTextPen(pg.mkPen(str(theme["axis"])))
            axis.setStyle(
                hideOverlappingLabels=True,
                autoExpandTextSpace=True,
                tickTextOffset=6,
            )
        plot.getAxis("bottom").setStyle(tickTextWidth=56)
        return plot

    def _build_plot_section(self, title: str, plot) -> QtWidgets.QWidget:
        section = QtWidgets.QWidget()
        section.setObjectName(f"{title.lower()}PlotSection")
        layout = QtWidgets.QHBoxLayout(section)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(8)
        if title == "Upper":
            controls = self._build_axis_control_panel(
                title,
                self.top_display_strip_combo,
                self.top_value_strip_combo,
                self.top_trace_strip_combo,
                self.top_xscale_combo,
            )
        else:
            controls = self._build_axis_control_panel(
                title,
                self.bottom_display_strip_combo,
                self.bottom_value_strip_combo,
                self.bottom_trace_strip_combo,
                self.bottom_xscale_combo,
            )
        layout.addWidget(controls)
        layout.addWidget(plot, 1)
        return section

    def _build_axis_control_panel(
        self,
        title: str,
        display_combo: QtWidgets.QComboBox,
        value_combo: QtWidgets.QComboBox,
        trace_combo: QtWidgets.QComboBox,
        xscale_combo: QtWidgets.QComboBox,
    ) -> QtWidgets.QWidget:
        panel = QtWidgets.QWidget()
        if title == "Upper":
            self.upper_axis_panel = panel
        else:
            self.lower_axis_panel = panel
        panel.setObjectName(f"{title.lower()}AxisPanel")
        panel.setFixedWidth(196)
        panel.setStyleSheet(self._axis_control_panel_stylesheet(self._theme()))
        layout = QtWidgets.QVBoxLayout(panel)
        layout.setContentsMargins(4, 4, 4, 4)
        layout.setSpacing(4)

        title_label = QtWidgets.QLabel(title)
        title_label.setObjectName("vnaPanelTitle")
        title_label.setAlignment(QtCore.Qt.AlignCenter)
        layout.addWidget(title_label)

        layout.addWidget(self._combo_row("x:", xscale_combo))
        layout.addWidget(self._combo_row("y:", display_combo))
        self._style_vna_control_combo(value_combo)
        layout.addWidget(value_combo)
        layout.addWidget(self._combo_row("active", trace_combo))
        chan_label = QtWidgets.QLabel("通道选择")
        chan_label.setObjectName("vnaControlLabel")
        layout.addWidget(chan_label)
        trace_list = self.top_trace_list if title == "Upper" else self.bottom_trace_list
        layout.addWidget(trace_list)
        layout.addStretch(1)
        return panel

    def _combo_row(self, label_text: str, combo: QtWidgets.QComboBox) -> QtWidgets.QWidget:
        row = QtWidgets.QWidget()
        layout = QtWidgets.QHBoxLayout(row)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(2)
        label = QtWidgets.QLabel(label_text)
        label.setObjectName("vnaControlLabel")
        label.setMinimumWidth(30 if len(label_text) <= 2 else 52)
        self._style_vna_control_combo(combo)
        layout.addWidget(label)
        layout.addWidget(combo, 1)
        return row

    @staticmethod
    def _style_vna_control_combo(combo: QtWidgets.QComboBox) -> None:
        combo.setMinimumWidth(0)
        combo.setSizePolicy(QtWidgets.QSizePolicy.Expanding, QtWidgets.QSizePolicy.Fixed)
        combo.setSizeAdjustPolicy(QtWidgets.QComboBox.AdjustToMinimumContentsLengthWithIcon)
        combo.setMinimumContentsLength(8)

    @staticmethod
    def _make_compact_combo(combo: QtWidgets.QComboBox, contents_length: int = 10) -> None:
        combo.setMinimumWidth(0)
        combo.setSizePolicy(QtWidgets.QSizePolicy.Expanding, QtWidgets.QSizePolicy.Fixed)
        combo.setSizeAdjustPolicy(QtWidgets.QComboBox.AdjustToMinimumContentsLengthWithIcon)
        combo.setMinimumContentsLength(contents_length)
        font = combo.font()
        font.setPointSize(max(7, font.pointSize() - 1))
        combo.setFont(font)

    def _build_axis_control_strip(
        self,
        title: str,
        display_combo: QtWidgets.QComboBox,
        value_combo: QtWidgets.QComboBox,
        trace_combo: QtWidgets.QComboBox,
    ) -> QtWidgets.QHBoxLayout:
        layout = QtWidgets.QHBoxLayout()
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(4)
        title_label = QtWidgets.QLabel(title)
        title_label.setMinimumWidth(48)
        for combo in (display_combo, value_combo, trace_combo):
            combo.setMinimumWidth(96)
        layout.addWidget(title_label)
        layout.addWidget(display_combo)
        layout.addWidget(value_combo)
        layout.addWidget(trace_combo)
        layout.addStretch(1)
        return layout

    def _build_menus(self) -> None:
        menu_bar = self.menuBar()

        file_menu = menu_bar.addMenu("文件")
        file_menu.addAction("打开 VNA", self._import_legacy_vna)
        self.save_session_action = file_menu.addAction("保存 VNA", self._save_session)
        self.save_default_action = file_menu.addAction("保存为默认", self._save_to_default_vna)
        self.device_connection_action = file_menu.addAction("设备连接...", self._open_device_connection)
        self.auto_device_action = file_menu.addAction("自动识别采集设备")
        self.auto_device_action.setCheckable(True)
        self.auto_device_action.setChecked(self._connection_preferences().get("auto_device_detection", True) is not False)
        self.auto_device_action.setToolTip(
            "空闲时自动识别 NI USB-4431 / USB2404；同时连接时沿用上次选择。"
            "其他 NI 型号、模拟、回放、网络设备保留手动选择（可关闭自动识别）。")
        self.auto_device_action.toggled.connect(self._auto_device_toggled)
        file_menu.addAction("导入 DASP 通道参数...", self._import_dasp_parameters)
        self.dc_removal_action = file_menu.addAction("自动去直流...", self._configure_dc_removal)
        file_menu.addAction("离线回放数据文件...", self._open_replay_file)
        file_menu.addAction("离线回放记录目录...", self._open_replay_folder)
        file_menu.addAction("采集质量报告...", self._show_acquisition_quality)
        file_menu.addSeparator()
        file_menu.addAction("检查更新", self._check_for_updates)
        file_menu.addSeparator()
        file_menu.addAction("退出", self.close)

        self.mc_setup_action = menu_bar.addAction("通道设置")
        self.mc_setup_action.triggered.connect(self._open_mc_setup_dialog)

        self.setup_action = menu_bar.addAction("设置")
        self.setup_action.triggered.connect(
            lambda: self._open_setup_page_dialog("设置", self.excitation_setup_page)
        )
        self.excitation_enabled_action = QtGui.QAction("启用 AO 激励", self)
        self.excitation_enabled_action.setCheckable(True)
        self.excitation_enabled_action.triggered.connect(self.exc_enable.setChecked)
        self.modal_enabled_action = QtGui.QAction("启用模态处理", self)
        self.modal_enabled_action.setCheckable(True)
        self.modal_enabled_action.triggered.connect(self.modal_enable_checkbox.setChecked)

        display_menu = menu_bar.addMenu("显示")
        self.single_layout_action = QtGui.QAction("Single", self)
        self.dual_layout_action = QtGui.QAction("Dual", self)
        self.control_panel_action = QtGui.QAction("Control Panel", self)
        self.control_panel_action.setCheckable(True)
        self.control_panel_action.setChecked(True)
        self.control_panel_action.triggered.connect(self._toggle_control_panel)
        self.overlay_action = QtGui.QAction("Overlay", self)
        self.overlay_action.setCheckable(True)
        self.overlay_action.triggered.connect(self.overlay_checkbox.setChecked)
        self.overlay_upper_action = display_menu.addAction("叠加上图", self._capture_top_overlay)
        self.overlay_lower_action = display_menu.addAction("叠加下图", self._capture_bottom_overlay)
        display_menu.addAction("清除叠加", self._clear_overlays)
        display_menu.addSeparator()
        self.cursor_action = QtGui.QAction("Cursor Readout", self)
        self.cursor_action.setCheckable(True)
        self.cursor_action.setChecked(True)
        self.cursor_action.triggered.connect(self._toggle_cursor_readout)
        self.markers_action = display_menu.addAction("标记")
        self.markers_action.setCheckable(True)
        self.markers_action.setChecked(False)
        self.markers_action.triggered.connect(
            lambda _checked=False: self._toggle_mark_at_cursor("top")
        )
        self.data_tip_action = QtGui.QAction("数据标注", self)
        self.data_tip_action.setCheckable(True)
        self.data_tip_action.setChecked(False)
        self.data_tip_action.triggered.connect(self._toggle_data_tips)
        self.grids_action = QtGui.QAction("Grids", self)
        self.grids_action.setCheckable(True)
        self.grids_action.setChecked(True)
        self.grids_action.triggered.connect(self._toggle_grids)
        self.axis_labels_action = QtGui.QAction("Axis Labels", self)
        self.axis_labels_action.setCheckable(True)
        self.axis_labels_action.setChecked(True)
        self.axis_labels_action.triggered.connect(self._update_axis_labels)
        display_menu.addSeparator()
        display_menu.addAction("打开当前图像", self._open_current_plot_window)
        advanced_menu = display_menu.addMenu("高级图像")
        self.advanced_display_actions: dict[str, QtGui.QAction] = {}
        for label, mode in self.ADVANCED_DISPLAY_MODE_ITEMS:
            action = advanced_menu.addAction(label)
            action.triggered.connect(
                lambda _checked=False, display_mode=mode: self._set_active_plot_display_mode(
                    display_mode
                )
            )
            self.advanced_display_actions[mode] = action
        display_menu.addSeparator()
        self.light_theme_action = QtGui.QAction("浅色主题", self)
        self.light_theme_action.setCheckable(True)
        self.light_theme_action.setChecked(self._theme_name == "light")
        self.light_theme_action.triggered.connect(self._toggle_light_theme)
        display_menu.addAction(self.light_theme_action)

        self.modal_menu_action = menu_bar.addAction("模态")
        self.modal_menu_action.triggered.connect(self._open_modal_parameters_dialog)
        self.force_window_action = QtGui.QAction("力窗", self)
        self.force_window_action.setCheckable(True)
        self.force_window_action.triggered.connect(self.force_window_checkbox.setChecked)
        self.exp_window_action = QtGui.QAction("指数窗", self)
        self.exp_window_action.setCheckable(True)
        self.exp_window_action.triggered.connect(self.exp_window_checkbox.setChecked)
        self.reject_double_hit_action = QtGui.QAction("双击剔除", self)
        self.reject_double_hit_action.setCheckable(True)
        self.reject_double_hit_action.triggered.connect(
            self.reject_double_hit_checkbox.setChecked
        )
        self.reject_overload_action = QtGui.QAction("过载剔除", self)
        self.reject_overload_action.setCheckable(True)
        self.reject_overload_action.triggered.connect(self.reject_overload_checkbox.setChecked)

        self.analysis_viewer_action = menu_bar.addAction("分析")
        self.analysis_viewer_action.triggered.connect(self._open_analysis_viewer)

    def eventFilter(self, watched, event) -> bool:  # noqa: N802 - Qt API
        if (hasattr(self, "average_progress")
                and event.type() in {QtCore.QEvent.Resize, QtCore.QEvent.Move,
                                     QtCore.QEvent.Show, QtCore.QEvent.LayoutRequest,
                                     QtCore.QEvent.FontChange, QtCore.QEvent.StyleChange}):
            self._position_average_progress()
        return super().eventFilter(watched, event)

    def _position_average_progress(self) -> None:
        menu = self.menuBar()
        action_right = max(
            (menu.actionGeometry(action).right() for action in menu.actions() if action.isVisible()),
            default=0,
        ) + 8
        available = menu.width() - action_right - 8
        if available <= 0:
            return
        width = min(available, max(190, self.average_progress.fontMetrics().horizontalAdvance(
            self.average_progress.format()) + 20))
        center = menu.mapFromGlobal(self.avg_button.mapToGlobal(
            QtCore.QPoint(self.avg_button.width() // 2, 0))).x()
        left = max(action_right, min(center - width // 2, menu.width() - width - 8))
        height = max(16, menu.height() - 4)
        self.average_progress.setGeometry(left, (menu.height() - height) // 2, width, height)

    def _open_analysis_viewer(self) -> None:
        if self._analysis_viewer is None:
            from python_vna.ui.analysis_viewer import AnalysisViewer

            self._analysis_viewer = AnalysisViewer(None, theme=self._theme())
            self._analysis_viewer.set_current_measurement_provider(
                lambda: (self.controller.state.measurement, self.session)
            )
        self._analysis_viewer.apply_theme(self._theme())
        self._analysis_viewer.sync_current_measurement(
            self.controller.state.measurement,
            session_config=self.session,
        )
        self._analysis_viewer.show()
        self.statusBar().showMessage("Analysis Viewer opened")

    def _check_for_updates(self) -> None:
        try:
            settings = load_update_settings()
            if settings is None:
                QtWidgets.QMessageBox.information(
                    self,
                    "检查更新",
                    "未配置更新地址。请在程序目录创建 update_config.json，并填写 NAS 上的 manifest.json 地址。",
                )
                return
            manifest = fetch_manifest(settings.manifest_url)
            decision = select_update(
                manifest,
                current_version=PYTHON_VNA_VERSION,
                manifest_url=settings.manifest_url,
                allow_full=True,
            )
            if not decision.available or decision.package is None:
                QtWidgets.QMessageBox.information(
                    self,
                    "检查更新",
                    f"当前版本：{decision.current_version}\n最新版本：{decision.latest_version}\n{decision.message}",
                )
                return
            reply = QtWidgets.QMessageBox.question(
                self,
                "发现更新",
                (
                    f"当前版本：{decision.current_version}\n"
                    f"最新版本：{decision.latest_version}\n\n"
                    "是否关闭当前程序并开始更新？"
                ),
                QtWidgets.QMessageBox.Yes | QtWidgets.QMessageBox.No,
                QtWidgets.QMessageBox.No,
            )
            if reply != QtWidgets.QMessageBox.Yes:
                return
            launch_updater_with_progress(
                self,
                manifest_url=settings.manifest_url,
                current_version=PYTHON_VNA_VERSION,
                restart_executable="PythonVNATest.exe",
            )
            self._request_update_exit()
        except Exception as exc:
            QtWidgets.QMessageBox.warning(self, "检查更新失败", str(exc))

    def _request_update_exit(self) -> None:
        self._update_exit_requested = True
        self._close_confirmed = True
        if self._tray_icon is not None:
            self._tray_icon.hide()
        QtCore.QTimer.singleShot(0, self.close)

    def _open_mc_setup_dialog(self) -> None:
        backend = self.controller.backend
        if (backend.__class__.__name__ == "NetDaqBackend"
                and backend.settings.transport == "usb" and backend.profile is None):
            self.statusBar().showMessage("USB2404 尚未配置，请选择 USB 配置后应用")
            self._open_device_connection()
            backend = self.controller.backend
            if backend.__class__.__name__ == "NetDaqBackend" and not backend.ready:
                return
        dialog = MCSetupDialog(self)
        dialog.exec()

    def _open_top_setup_dialog(self, tab_name: str) -> None:
        if not hasattr(self, "top_control_tabs"):
            return
        dialog = QtWidgets.QDialog(self)
        dialog.setWindowTitle(self.TOP_SETUP_TITLES.get(tab_name, tab_name))
        dialog.setStyleSheet(self.styleSheet())
        layout = QtWidgets.QVBoxLayout(dialog)
        layout.setContentsMargins(8, 8, 8, 8)
        tabs = self.top_control_tabs
        tabs.setParent(dialog)
        tabs.setVisible(True)
        layout.addWidget(tabs)
        display_tab_name = self.TOP_SETUP_TITLES.get(tab_name, tab_name)
        for index in range(tabs.count()):
            if tabs.tabText(index) in {tab_name, display_tab_name}:
                tabs.setCurrentIndex(index)
                break
        buttons = QtWidgets.QDialogButtonBox(QtWidgets.QDialogButtonBox.Close)
        buttons.rejected.connect(dialog.reject)
        layout.addWidget(buttons)
        dialog.resize(820, 360)
        try:
            dialog.exec()
        finally:
            tabs.setParent(self)
            tabs.hide()

    def _open_setup_page_dialog(self, title: str, page: QtWidgets.QWidget) -> None:
        dialog = QtWidgets.QDialog(self)
        dialog.setWindowTitle(self.TOP_SETUP_TITLES.get(title, title))
        dialog.setStyleSheet(self.styleSheet())
        layout = QtWidgets.QVBoxLayout(dialog)
        layout.setContentsMargins(8, 8, 8, 8)
        page.setParent(dialog)
        page.setVisible(True)
        layout.addWidget(page)
        buttons = QtWidgets.QDialogButtonBox(QtWidgets.QDialogButtonBox.Close)
        buttons.rejected.connect(dialog.reject)
        layout.addWidget(buttons)
        self._fit_setup_page_dialog(dialog, page, title)
        try:
            dialog.exec()
        finally:
            page.setParent(self.top_control_tabs)
            page.hide()

    @staticmethod
    def _fit_setup_page_dialog(dialog: QtWidgets.QDialog, page: QtWidgets.QWidget, title: str) -> None:
        page.adjustSize()
        dialog.adjustSize()
        page_hint = page.sizeHint()
        dialog_hint = dialog.sizeHint()
        setup_titles = {"Setup", "设置"}
        min_width = 760 if title in setup_titles else 620
        min_height = 190 if title in setup_titles else 230
        width = max(min_width, dialog_hint.width(), page_hint.width() + 32)
        height = max(min_height, dialog_hint.height(), page_hint.height() + 82)
        dialog.setMinimumSize(width, height)
        dialog.resize(width, height)

    def _open_modal_parameters_dialog(self) -> None:
        dialog = QtWidgets.QDialog(self)
        dialog.setWindowTitle("模态参数")
        dialog.setModal(True)
        theme = self._theme()
        dialog.setStyleSheet(
            self._theme_stylesheet(
            """
            QDialog {
                background: @window_bg@;
            }
            QLabel {
                background: @cell_bg@;
                color: @label_text@;
                font-size: 8pt;
                font-weight: 600;
                padding: 4px 6px;
                border-radius: 4px;
            }
            QDoubleSpinBox {
                background: @control_bg@;
                color: @text@;
                font-size: 8pt;
                font-weight: normal;
                min-height: 22px;
                border: 1px solid @control_border@;
                border-radius: 4px;
                padding: 1px 20px 1px 6px;
            }
            QDoubleSpinBox::up-button {
                subcontrol-origin: border;
                subcontrol-position: top right;
                width: 18px;
                height: 11px;
                border-left: 1px solid @border@;
                border-bottom: 1px solid @border@;
                background: @cell_bg@;
                border-top-right-radius: 6px;
            }
            QDoubleSpinBox::down-button {
                subcontrol-origin: border;
                subcontrol-position: bottom right;
                width: 18px;
                height: 11px;
                border-left: 1px solid @border@;
                background: @cell_bg@;
                border-bottom-right-radius: 6px;
            }
            QDoubleSpinBox::up-arrow {
                image: none;
                width: 0;
                height: 0;
                border-left: 4px solid transparent;
                border-right: 4px solid transparent;
                border-bottom: 6px solid @label_text@;
            }
            QDoubleSpinBox::down-arrow {
                image: none;
                width: 0;
                height: 0;
                border-left: 4px solid transparent;
                border-right: 4px solid transparent;
                border-top: 6px solid @label_text@;
            }
            QPushButton {
                background: @control_bg@;
                color: @text@;
                font-size: 8pt;
                font-weight: 600;
                min-width: 70px;
                min-height: 20px;
                border: 1px solid @control_border@;
                border-radius: 4px;
            }
            QPushButton:hover {
                background: @cell_bg@;
                border-color: @accent@;
                color: @accent@;
            }
            QPushButton[role="primary"] {
                background: @accent@;
                color: @on_accent@;
                border-color: @accent@;
            }
            """,
            theme,
            )
        )
        layout = QtWidgets.QVBoxLayout(dialog)
        layout.setContentsMargins(12, 10, 12, 10)
        layout.setSpacing(8)
        form = QtWidgets.QFormLayout()
        form.setContentsMargins(0, 0, 0, 0)
        form.setHorizontalSpacing(10)
        form.setVerticalSpacing(7)
        form.setFieldGrowthPolicy(QtWidgets.QFormLayout.FieldsStayAtSizeHint)

        edits: dict[str, QtWidgets.QDoubleSpinBox] = {}
        specs = [
            (
                "double_hit_threshold",
                "双击幅值 %",
                10.0,
                100.0,
                self.double_hit_threshold_edit.value() * 100.0,
                "仅在处理栏选择双击剔除时生效",
            ),
            (
                "double_hit_delay",
                "双击延迟 %",
                20.0,
                50.0,
                self.double_hit_delay_edit.value() * 100.0,
                "仅在处理栏选择双击剔除时生效",
            ),
            (
                "force_window",
                "力窗宽度 %",
                5.0,
                100.0,
                self.force_window_fraction_edit.value() * 100.0,
                "仅在处理栏选择自定义模态窗时生效",
            ),
            (
                "exp_decay",
                "指数窗衰减 %",
                1.0,
                100.0,
                self.exp_window_decay_edit.value() * 100.0,
                "仅在处理栏选择自定义模态窗时生效",
            ),
        ]
        for key, label_text, minimum, maximum, value, tooltip in specs:
            edit = CompactDoubleSpinBox()
            edit.setRange(minimum, maximum)
            edit.setDecimals(1)
            edit.setSingleStep(1.0)
            edit.setValue(min(max(value, minimum), maximum))
            edit.setToolTip(tooltip)
            edit.setButtonSymbols(QtWidgets.QAbstractSpinBox.UpDownArrows)
            edit.setFixedWidth(78)
            edits[key] = edit
            label = QtWidgets.QLabel(label_text)
            label.setMinimumWidth(210)
            label.setToolTip(tooltip)
            form.addRow(label, edit)
        layout.addLayout(form)

        smart_group = QtWidgets.QGroupBox("智能选锤 · 平均采集")
        smart_form = QtWidgets.QFormLayout(smart_group)
        modal = self.session.acquisition.modal
        smart_enable = QtWidgets.QCheckBox("启用智能选锤")
        smart_enable.setObjectName("smartHitEnabled")
        smart_enable.setChecked(modal.smart_hit_enabled)
        smart_form.addRow(smart_enable)
        explanation = QtWidgets.QLabel("每帧触发＋线性平均≥3次时生效；自动检查过载和双击。")
        explanation.setWordWrap(True)
        smart_form.addRow(explanation)
        auto_range = QtWidgets.QCheckBox("首锤自动量程/触发（仅参考通道，本次锁定）")
        auto_range.setObjectName("smartHitAutoRange")
        auto_range.setChecked(modal.smart_hit_auto_range_enabled)
        auto_range.setToolTip("首锤电压峰值预留20%余量后向上选量程，Abs Level设为峰值的35%；后续超过锁定量程或硬件范围仍剔除。")
        smart_form.addRow(auto_range)
        smart_edits = {}
        reference = next((channel for channel in self.session.ai_channels
                          if channel.name == self.session.acquisition.reference_channel), None)
        unit = reference.engineering_unit if reference is not None else "V"
        smart_specs = [
            ("smart_hit_initial_trigger_v", "首锤捕获阈值 V", modal.smart_hit_initial_trigger_v, 0.000001, 9.999999),
            ("smart_hit_tolerance", "FRF 一致性容差 %", modal.smart_hit_tolerance * 100, 0.1, 200.0),
            ("smart_hit_min_hz", "判定频率下限 Hz", modal.smart_hit_min_hz, 0.0, 1e6),
            ("smart_hit_max_hz", "判定频率上限 Hz（0=跟随带宽）", modal.smart_hit_max_hz, 0.0, 1e6),
            ("smart_hit_force_min", f"力峰值下限 {unit}", modal.smart_hit_force_min, 0.0, 1e12),
            ("smart_hit_force_max", f"力峰值上限 {unit}", modal.smart_hit_force_max, 0.0, 1e12),
        ]
        for key, text, value, minimum, maximum in smart_specs:
            edit = CompactDoubleSpinBox()
            edit.setObjectName(key)
            edit.setDecimals(6 if key == "smart_hit_initial_trigger_v" else 2)
            edit.setRange(minimum, maximum)
            edit.setValue(value)
            edit.setMinimumWidth(100)
            smart_edits[key] = edit
            smart_form.addRow(text, edit)
        capture_edit = smart_edits["smart_hit_initial_trigger_v"]
        capture_edit.setSingleStep(0.001)
        capture_edit.setToolTip(
            "仅智能选锤＋首锤自动量程生效时使用。每轮平均独立使用此电压，不乘通道量程，"
            "也不继承上一轮阈值；首锤后切换为峰值的35%。默认10 mV，噪声误触发时可上调，"
            "弱敲击不触发时可下调。不增加等待或预采帧。"
        )
        def sync_capture_enabled() -> None:
            capture_edit.setEnabled(smart_enable.isChecked() and auto_range.isChecked())
        smart_enable.toggled.connect(sync_capture_enabled)
        auto_range.toggled.connect(sync_capture_enabled)
        sync_capture_enabled()
        force_limits = QtWidgets.QCheckBox("限制敲击力范围（使用参考通道工程单位）")
        force_limits.setChecked(modal.smart_hit_force_limits)
        smart_form.insertRow(7, force_limits)
        for key in ("smart_hit_force_min", "smart_hit_force_max"):
            smart_edits[key].setEnabled(force_limits.isChecked())
            force_limits.toggled.connect(smart_edits[key].setEnabled)
        response_list = QtWidgets.QListWidget()
        response_list.setObjectName("smartHitResponses")
        response_list.setMaximumHeight(78)
        response_list.setStyleSheet(self._trace_list_stylesheet(theme))
        for channel in self.session.ai_channels:
            if not channel.enabled or channel.name == self.session.acquisition.reference_channel:
                continue
            item = QtWidgets.QListWidgetItem(f"{channel.name}  {channel.label}")
            item.setData(QtCore.Qt.UserRole, channel.name)
            item.setFlags(item.flags() | QtCore.Qt.ItemIsUserCheckable)
            checked = modal.smart_hit_response_channels is None or channel.name in modal.smart_hit_response_channels
            item.setCheckState(QtCore.Qt.Checked if checked else QtCore.Qt.Unchecked)
            response_list.addItem(item)
        smart_form.addRow("参与判定通道（勾选项均须通过）", response_list)
        layout.addWidget(smart_group)

        buttons = QtWidgets.QDialogButtonBox(
            QtWidgets.QDialogButtonBox.Apply | QtWidgets.QDialogButtonBox.Cancel
        )
        buttons.button(QtWidgets.QDialogButtonBox.Apply).setText("应用")
        buttons.button(QtWidgets.QDialogButtonBox.Cancel).setText("取消")
        buttons.button(QtWidgets.QDialogButtonBox.Apply).setEnabled(
            self._acquisition_thread is None and self._recording_thread is None
        )

        def apply_values() -> None:
            selected = [response_list.item(index).data(QtCore.Qt.UserRole)
                        for index in range(response_list.count())
                        if response_list.item(index).checkState() == QtCore.Qt.Checked]
            if smart_enable.isChecked() and not selected:
                QtWidgets.QMessageBox.warning(dialog, "智能选锤", "请至少选择一个判定响应通道")
                return
            if force_limits.isChecked() and smart_edits["smart_hit_force_min"].value() >= smart_edits["smart_hit_force_max"].value():
                QtWidgets.QMessageBox.warning(dialog, "智能选锤", "力峰值下限必须小于上限")
                return
            maximum = smart_edits["smart_hit_max_hz"].value() or self.session.acquisition.bandwidth_hz
            if smart_enable.isChecked() and smart_edits["smart_hit_min_hz"].value() >= min(maximum, self.session.acquisition.bandwidth_hz):
                QtWidgets.QMessageBox.warning(dialog, "智能选锤", "判定频率下限必须小于有效频率上限")
                return
            self.double_hit_threshold_edit.setValue(edits["double_hit_threshold"].value() / 100.0)
            self.double_hit_delay_edit.setValue(edits["double_hit_delay"].value() / 100.0)
            self.force_window_fraction_edit.setValue(edits["force_window"].value() / 100.0)
            self.exp_window_decay_edit.setValue(edits["exp_decay"].value() / 100.0)
            self._read_session_from_widgets()
            settings = self.session.acquisition.modal
            settings.smart_hit_enabled = smart_enable.isChecked()
            settings.smart_hit_auto_range_enabled = auto_range.isChecked()
            settings.smart_hit_response_channels = None if len(selected) == response_list.count() else selected
            settings.smart_hit_force_limits = force_limits.isChecked()
            for key, edit in smart_edits.items():
                setattr(settings, key, edit.value() / 100 if key == "smart_hit_tolerance" else edit.value())
            self.statusBar().showMessage("模态参数已应用")

        buttons.clicked.connect(
            lambda button: (
                apply_values()
                if buttons.standardButton(button) == QtWidgets.QDialogButtonBox.Apply
                else dialog.reject()
            )
        )
        layout.addWidget(buttons)
        dialog.setMinimumSize(380, 170)
        dialog.resize(490, 630)
        dialog.exec()
        dialog.deleteLater()

    def _toggle_grids(self, enabled: bool) -> None:
        alpha = float(self._theme().get("grid_alpha", 0.14))
        self.top_plot.showGrid(x=enabled, y=enabled, alpha=alpha)
        self.bottom_plot.showGrid(x=enabled, y=enabled, alpha=alpha)

    def _toggle_cursor_readout(self, enabled: bool) -> None:
        enabled = bool(enabled) and not self._data_tip_enabled
        self._cursor_enabled = enabled
        if hasattr(self, "cursor_action"):
            with QtCore.QSignalBlocker(self.cursor_action):
                self.cursor_action.setChecked(enabled)
                self.cursor_action.setEnabled(not self._data_tip_enabled)
        if not enabled:
            self.top_cursor_label.setText("Top Cursor: off")
            self.bottom_cursor_label.setText("Bottom Cursor: off")
            self._cursor_positions["top"] = None
            self._cursor_positions["bottom"] = None
            for key in ("top", "bottom"):
                if self._cursor_lines[key] is not None:
                    self._cursor_lines[key].setVisible(False)
                if self._cursor_points[key] is not None:
                    self._cursor_points[key].setData([], [])
                    self._cursor_points[key].setVisible(False)
                if self._cursor_texts[key] is not None:
                    self._cursor_texts[key].setVisible(False)
        else:
            self.top_cursor_label.setText("Top Cursor: --")
            self.bottom_cursor_label.setText("Bottom Cursor: --")

    def _create_cursor_items(self, plot, key: str) -> None:
        palette = self._cursor_palette()
        line = pg.InfiniteLine(angle=90, movable=False, pen=pg.mkPen(palette["line"], width=1.4))
        line.setZValue(CURSOR_Z)
        line.setVisible(False)
        plot.addItem(line, ignoreBounds=True)
        point = pg.ScatterPlotItem(
            size=10,
            symbol="+",
            brush=pg.mkBrush(255, 255, 255, 0),
            pen=pg.mkPen(palette["line"], width=1.8),
            pxMode=True,
        )
        point.setZValue(CURSOR_Z + 1)
        point.setVisible(False)
        plot.addItem(point)
        text = pg.TextItem(
            text="",
            color=palette["text"],
            anchor=(-0.05, 1.05),
            fill=pg.mkBrush(palette["fill"]),
            border=pg.mkPen(palette["border"], width=0.9),
        )
        text.setZValue(CURSOR_Z + 2)
        text.setVisible(False)
        plot.addItem(text)
        self._cursor_lines[key] = line
        self._cursor_points[key] = point
        self._cursor_texts[key] = text

    def _cursor_palette(self) -> dict[str, object]:
        return _cursor_palette_for_background(str(self._theme().get("plot_bg", "#ffffff")))

    def _apply_cursor_theme(self) -> None:
        palette = self._cursor_palette()
        for key in ("top", "bottom"):
            if self._cursor_lines.get(key) is not None:
                self._cursor_lines[key].setPen(pg.mkPen(palette["line"], width=1.4))
            if self._cursor_points.get(key) is not None:
                self._cursor_points[key].setPen(pg.mkPen(palette["line"], width=1.8))
                self._cursor_points[key].setBrush(pg.mkBrush(255, 255, 255, 0))
            if self._cursor_texts.get(key) is not None:
                _apply_text_item_style(
                    self._cursor_texts[key],
                    color=palette["text"],
                    fill=palette["fill"],
                    border=palette["border"],
                )

    def _attach_cursor_tracking(self, plot, key: str) -> None:
        def _handle_mouse_move(event):
            if not self._cursor_enabled:
                return
            pos = event[0]
            if plot.sceneBoundingRect().contains(pos):
                if not (QtWidgets.QApplication.mouseButtons() & QtCore.Qt.LeftButton):
                    return
                mouse_point = plot.getPlotItem().vb.mapSceneToView(pos)
                cursor_x = self._x_from_plot_coord(key, float(mouse_point.x()))
                cursor_y = self._y_from_plot_coord(key, float(mouse_point.y()))
                self._move_cursor_to_point(key, cursor_x, cursor_y)

        pg.SignalProxy(plot.scene().sigMouseMoved, rateLimit=30, slot=_handle_mouse_move)

    def _set_cursor_position(
        self,
        key: str,
        cursor_x: float,
        cursor_y: float,
        trace_name: str | None = None,
        announce: bool = True,
    ) -> bool:
        if self._data_tip_enabled:
            return False
        if trace_name:
            self._set_active_trace(key, trace_name)
        self._cursor_positions[key] = (cursor_x, cursor_y)
        if not self._cursor_enabled:
            self._cursor_enabled = True
            if hasattr(self, "cursor_action"):
                self.cursor_action.blockSignals(True)
                self.cursor_action.setChecked(True)
                self.cursor_action.blockSignals(False)
            if key == "top":
                self.bottom_cursor_label.setText("Bottom Cursor: --" if self._cursor_positions["bottom"] is None else self.bottom_cursor_label.text())
            else:
                self.top_cursor_label.setText("Top Cursor: --" if self._cursor_positions["top"] is None else self.top_cursor_label.text())
        plot_x = self._x_to_plot_coord(key, cursor_x)
        plot_y = self._y_to_plot_coord(key, cursor_y)
        if self._cursor_lines[key] is not None:
            self._cursor_lines[key].setValue(plot_x)
            self._cursor_lines[key].setVisible(True)
        if self._cursor_points[key] is not None:
            self._cursor_points[key].setData([plot_x], [plot_y])
            self._cursor_points[key].setVisible(True)
        if self._cursor_texts[key] is not None:
            self._cursor_texts[key].setText(f"X {cursor_x:.6g}\nY {cursor_y:.6g}")
            if hasattr(self._cursor_texts[key], "setAnchor"):
                self._cursor_texts[key].setAnchor(
                    self._data_tip_anchor_for_plot_point(key, plot_x, plot_y)
                )
            self._cursor_texts[key].setPos(plot_x, plot_y)
            self._cursor_texts[key].setVisible(True)
        label = self.top_cursor_label if key == "top" else self.bottom_cursor_label
        label.setText(f"{key.title()} Cursor: x={cursor_x:.4g}, y={cursor_y:.4g}")
        if self._mark_enabled.get(key, False):
            self._marker_positions[key][1] = cursor_x
            self._refresh_markers(key)
        self._update_marker_readout(key)
        if announce:
            self.statusBar().showMessage(
                f"{key.title()} cursor on {self._active_trace_names.get(key) or '--'}: "
                f"x={cursor_x:.4g}, y={cursor_y:.4g}"
            )
        return True

    def _move_cursor_to_point(self, key: str, click_x: float, click_y: float) -> bool:
        trace_name = self._nearest_trace_name(key, click_x, click_y)
        if trace_name:
            self._set_active_trace(key, trace_name)
        cursor_x, cursor_y = self._nearest_curve_point_2d(key, click_x, click_y)
        if cursor_x is None or cursor_y is None:
            cursor_x, cursor_y = self._nearest_curve_point(key, click_x)
        if cursor_x is None or cursor_y is None:
            return False
        return self._set_cursor_position(key, cursor_x, cursor_y)

    def _move_cursor_from_scene_pos(self, key: str, scene_pos) -> bool:
        self._set_active_plot_key(key)
        plot = self._plot_widget_for_key(key)
        if not plot.sceneBoundingRect().contains(scene_pos):
            return False
        mouse_point = plot.getPlotItem().vb.mapSceneToView(scene_pos)
        click_x = self._x_from_plot_coord(key, float(mouse_point.x()))
        click_y = self._y_from_plot_coord(key, float(mouse_point.y()))
        return self._move_cursor_to_point(key, click_x, click_y)

    def _attach_dynamic_y_scaling(self, plot, key: str) -> None:
        def _handle_x_range_changed(_view_box, _view_range) -> None:
            if self._axis_scaling_key == key:
                return
            if not self._auto_y_follow_visible_x.get(key, False):
                return
            if self._manual_y_ranges.get(key) is not None:
                return
            if not self._last_plot_cache.get(key):
                return
            self._apply_axis_scale(key, preserve_x=True, y_scope="visible")

        plot.getPlotItem().vb.sigXRangeChanged.connect(_handle_x_range_changed)

    def _attach_axis_history(self, plot, key: str) -> None:
        def _handle_range_changed(_view_box, _ranges) -> None:
            if self._axis_scaling_key == key or self._axis_history_suspended:
                self._last_view_ranges[key] = self._current_plot_ranges(plot)
                return
            current = self._current_plot_ranges(plot)
            previous = self._last_view_ranges.get(key)
            if previous is not None and not self._ranges_close(previous, current):
                self._axis_range_history[key].append(previous)
            self._last_view_ranges[key] = current

        plot.getPlotItem().vb.sigRangeChanged.connect(_handle_range_changed)

    @staticmethod
    def _current_plot_ranges(plot) -> tuple[tuple[float, float], tuple[float, float]]:
        x_range, y_range = plot.viewRange()
        return (
            (float(x_range[0]), float(x_range[1])),
            (float(y_range[0]), float(y_range[1])),
        )

    @staticmethod
    def _ranges_close(
        left: tuple[tuple[float, float], tuple[float, float]],
        right: tuple[tuple[float, float], tuple[float, float]],
    ) -> bool:
        return bool(np.allclose(np.asarray(left, dtype=float), np.asarray(right, dtype=float)))

    def _restore_axis_history(self, key: str) -> bool:
        if not self._axis_range_history[key]:
            self._auto_scale_plot_xy(key)
            return False
        plot = self._plot_widget_for_key(key)
        x_range, y_range = self._axis_range_history[key].pop()
        self._axis_history_suspended = True
        try:
            plot.setXRange(x_range[0], x_range[1], padding=0.0)
            plot.setYRange(y_range[0], y_range[1], padding=0.0)
            self._last_view_ranges[key] = (x_range, y_range)
        finally:
            self._axis_history_suspended = False
        self.statusBar().showMessage(f"Restored previous {key} axis range")
        return True

    def _attach_plot_context_menu(self, plot, key: str) -> None:
        plot.setContextMenuPolicy(QtCore.Qt.CustomContextMenu)
        plot.customContextMenuRequested.connect(
            lambda pos, plot_key=key, plot_widget=plot: self._show_plot_context_menu(
                plot_widget, plot_key, pos
            )
        )

    def _show_plot_context_menu(self, plot, key: str, pos: QtCore.QPoint) -> None:
        if self._suppress_next_plot_context_menu:
            self._suppress_next_plot_context_menu = False
            return
        menu, actions = self._build_plot_context_menu(plot, key)
        action = menu.exec(plot.mapToGlobal(pos))
        if action is None:
            return
        if action is actions["restore_zoom"]:
            self._restore_axis_history(key)
        elif action is actions["auto_scale"]:
            self._auto_scale_plot_xy(key)
        elif action is actions["cursor_readout"]:
            enabled = not self._cursor_enabled
            self._toggle_cursor_readout(enabled)
            self.cursor_action.setChecked(enabled)

    def _build_plot_context_menu(self, plot, key: str) -> tuple[QtWidgets.QMenu, dict[str, QtGui.QAction]]:
        menu = QtWidgets.QMenu(plot)
        menu.setToolTipsVisible(True)
        actions: dict[str, QtGui.QAction] = {}
        actions["restore_zoom"] = menu.addAction("返回上一缩放")
        actions["restore_zoom"].setToolTip("恢复上一次缩放范围；没有历史范围时自动适应。")
        actions["auto_scale"] = menu.addAction("自动范围")
        actions["auto_scale"].setToolTip("将当前图窗恢复到当前数据的 X/Y 范围。")
        menu.addSeparator()
        actions["cursor_readout"] = menu.addAction("游标读数")
        actions["cursor_readout"].setCheckable(True)
        actions["cursor_readout"].setChecked(self._cursor_enabled)
        actions["cursor_readout"].setEnabled(not self._data_tip_enabled)
        return menu, actions

    def _toggle_markers(self, enabled: bool) -> None:
        self._markers_enabled = enabled
        for key in ("top", "bottom"):
            self._mark_enabled[key] = enabled and self._mark_enabled.get(key, False)
            self._set_mark_button_checked(key, self._mark_enabled[key])
        self._refresh_markers("top")
        self._refresh_markers("bottom")
        self._update_marker_readout("top")
        self._update_marker_readout("bottom")

    def _set_mark_button_checked(self, key: str, checked: bool) -> None:
        button = getattr(self, f"{key}_mark_button", None)
        if button is None:
            return
        button.blockSignals(True)
        button.setChecked(checked)
        button.blockSignals(False)

    def _toggle_data_tips(self, enabled: bool) -> None:
        self._data_tip_enabled = enabled
        self._toggle_cursor_readout(not enabled)
        for button_name in ("top_data_tip_button", "bottom_data_tip_button", "toolbar_data_tip_button"):
            button = getattr(self, button_name, None)
            if button is not None:
                button.blockSignals(True)
                button.setChecked(enabled)
                button.blockSignals(False)
        if hasattr(self, "data_tip_action"):
            self.data_tip_action.blockSignals(True)
            self.data_tip_action.setChecked(enabled)
            self.data_tip_action.blockSignals(False)
        state = "开启" if enabled else "关闭"
        self.statusBar().showMessage(f"数据标注模式：{state}")

    def _create_marker_lines(self, plot, key: str) -> None:
        theme = self._theme()
        colors = [
            str(theme.get("marker_a", "#e0a04a")),
            str(theme.get("marker_b", "#2a9aab")),
        ]
        pens = [pg.mkPen(color, width=1.2) for color in colors]
        for index, pen in enumerate(pens):
            line = pg.InfiniteLine(angle=90, movable=True, pen=pen)
            line.setZValue(MARKER_Z)
            line.setVisible(False)
            line.sigPositionChanged.connect(
                lambda line_obj, plot_key=key, marker_index=index: self._handle_marker_line_drag(
                    plot_key, marker_index, line_obj
                )
            )
            plot.addItem(line, ignoreBounds=True)
            self._marker_lines[key].append(line)

    def _create_marker_points(self, plot, key: str) -> None:
        theme = self._theme()
        colors = [
            str(theme.get("marker_a", "#e0a04a")),
            str(theme.get("marker_b", "#2a9aab")),
        ]
        brushes = [pg.mkBrush(color) for color in colors]
        for index, brush in enumerate(brushes):
            point = pg.ScatterPlotItem(
                size=12,
                symbol="o",
                brush=brush,
                pen=pg.mkPen("k", width=0.8),
                pxMode=True,
            )
            point.setZValue(MARKER_Z + 1)
            point.setVisible(False)
            plot.addItem(point)
            self._marker_points[key].append(point)
            text = pg.TextItem(
                text="",
                color=colors[index],
                anchor=(0, 1),
            )
            text.setZValue(MARKER_Z + 2)
            text.setVisible(False)
            plot.addItem(text)
            self._marker_texts[key].append(text)

    def _add_marker_history_point(self, plot, key: str, marker_x: float, marker_y: float) -> None:
        history_point = pg.ScatterPlotItem(
            size=8,
            symbol="x",
            brush=pg.mkBrush(255, 255, 255, 0),
            pen=pg.mkPen("#f5f5f5", width=1.0),
            pxMode=True,
        )
        history_point.setZValue(MARKER_Z + 1)
        plot_x = self._x_to_plot_coord(key, marker_x)
        plot_y = self._y_to_plot_coord(key, marker_y)
        history_point.setData([plot_x], [plot_y])
        plot.addItem(history_point)
        history_text = pg.TextItem(
            text=f"X={marker_x:.6g}\nY={marker_y:.6g}",
            color="#f5f5f5",
            anchor=(0, 1),
        )
        history_text.setZValue(MARKER_Z + 2)
        history_text.setPos(plot_x, plot_y)
        plot.addItem(history_text)
        self._marker_history_points[key].append(history_point)
        self._marker_history_texts[key].append(history_text)

    def _clear_marker_history(self, key: str) -> None:
        plot = self._plot_widget_for_key(key)
        for item in self._marker_history_points[key]:
            plot.removeItem(item)
        for item in self._marker_history_texts[key]:
            plot.removeItem(item)
        self._marker_history_points[key].clear()
        self._marker_history_texts[key].clear()

    def _nearest_curve_point_for_trace(
        self, key: str, trace_name: str | None, click_x: float, click_y: float
    ) -> tuple[float | None, float | None]:
        if not trace_name:
            return self._nearest_curve_point_2d(key, click_x, click_y)
        curves = self._last_plot_cache.get(key, {})
        curve = curves.get(trace_name)
        if curve is None:
            return self._nearest_curve_point_2d(key, click_x, click_y)
        x_data, y_data = curve
        x_arr = np.asarray(x_data, dtype=float)
        y_arr = np.asarray(y_data, dtype=float)
        if x_arr.size == 0 or y_arr.size == 0:
            return None, None
        point_count = min(x_arr.size, y_arr.size)
        x_arr = x_arr[:point_count]
        y_arr = y_arr[:point_count]
        finite = np.isfinite(x_arr) & np.isfinite(y_arr)
        if not np.any(finite):
            return None, None
        x_arr = x_arr[finite]
        y_arr = y_arr[finite]
        plot = self._plot_widget_for_key(key)
        x_range, y_range = plot.viewRange()
        x_span = max(abs(x_range[1] - x_range[0]), 1e-9)
        y_span = max(abs(y_range[1] - y_range[0]), 1e-9)
        click_plot_x = self._x_to_plot_coord(key, click_x)
        click_plot_y = self._y_to_plot_coord(key, click_y)
        plot_x = np.asarray([self._x_to_plot_coord(key, float(value)) for value in x_arr])
        plot_y = np.asarray([self._y_to_plot_coord(key, float(value)) for value in y_arr])
        scores = ((plot_x - click_plot_x) / x_span) ** 2 + ((plot_y - click_plot_y) / y_span) ** 2
        index = int(np.nanargmin(scores))
        return float(x_arr[index]), float(y_arr[index])

    def _update_data_tip_position(
        self, key: str, data_tip: dict[str, object], tip_x: float, tip_y: float
    ) -> None:
        plot_x = self._x_to_plot_coord(key, tip_x)
        plot_y = self._y_to_plot_coord(key, tip_y)
        data_tip["x"] = tip_x
        data_tip["y"] = tip_y
        point = data_tip["point"]
        text = data_tip["text"]
        point.setData([plot_x], [plot_y])
        text.setText(f"X {tip_x:.6g}\nY {tip_y:.6g}")
        if hasattr(text, "setAnchor"):
            text.setAnchor(
                data_tip.get("label_anchor")
                if data_tip.get("label_anchor_manual")
                else self._data_tip_anchor_for_plot_point(key, plot_x, plot_y)
            )
        text.setPos(plot_x, plot_y)

    def _drag_data_tip_label_to_scene_pos(
        self, key: str, data_tip: dict[str, object], scene_pos
    ) -> bool:
        plot = self._plot_widget_for_key(key)
        mouse_point = plot.getPlotItem().vb.mapSceneToView(scene_pos)
        point_x = self._x_to_plot_coord(key, float(data_tip["x"]))
        point_y = self._y_to_plot_coord(key, float(data_tip["y"]))
        anchor = _data_tip_anchor_for_label_drag(
            float(mouse_point.x()),
            float(mouse_point.y()),
            point_x,
            point_y,
        )
        data_tip["label_anchor"] = anchor
        data_tip["label_anchor_manual"] = True
        text = data_tip["text"]
        if hasattr(text, "setAnchor"):
            text.setAnchor(anchor)
        self.statusBar().showMessage(f"{key.title()} data tip label moved")
        return True

    def _data_tip_anchor_for_plot_point(self, key: str, plot_x: float, plot_y: float) -> tuple[float, float]:
        plot = self._plot_widget_for_key(key)
        try:
            x_range, y_range = plot.viewRange()
        except Exception:
            return (-0.05, 1.05)
        x_min, x_max = x_range
        y_min, y_max = y_range
        x_span = max(float(x_max - x_min), 1e-20)
        y_span = max(float(y_max - y_min), 1e-20)
        near_right = (float(plot_x) - float(x_min)) / x_span > 0.72
        near_top = (float(plot_y) - float(y_min)) / y_span > 0.72
        return (1.05 if near_right else -0.05, -0.05 if near_top else 1.05)

    def _drag_data_tip_to_scene_pos(self, key: str, data_tip: dict[str, object], scene_pos) -> bool:
        plot = self._plot_widget_for_key(key)
        mouse_point = plot.getPlotItem().vb.mapSceneToView(scene_pos)
        click_x = self._x_from_plot_coord(key, float(mouse_point.x()))
        click_y = self._y_from_plot_coord(key, float(mouse_point.y()))
        tip_x, tip_y = self._nearest_curve_point_for_trace(
            key, data_tip.get("trace"), click_x, click_y
        )
        if tip_x is None or tip_y is None:
            return False
        self._update_data_tip_position(key, data_tip, tip_x, tip_y)
        self.statusBar().showMessage(
            f"{key.title()} data tip moved: x={tip_x:.4g}, y={tip_y:.4g}"
        )
        return True

    def _place_data_tip(self, key: str, click_x: float, click_y: float) -> bool:
        trace_name = self._nearest_trace_name(key, click_x, click_y)
        if trace_name:
            self._set_active_trace(key, trace_name)
        tip_x, tip_y = self._nearest_curve_point_2d(key, click_x, click_y)
        if tip_x is None or tip_y is None:
            tip_x, tip_y = self._nearest_curve_point(key, click_x)
        if tip_x is None or tip_y is None:
            return False
        plot = self._plot_widget_for_key(key)
        plot_x = self._x_to_plot_coord(key, tip_x)
        plot_y = self._y_to_plot_coord(key, tip_y)
        data_tip: dict[str, object] = {
            "trace": trace_name,
            "x": tip_x,
            "y": tip_y,
        }
        point = DataTipPoint(
            [plot_x],
            [plot_y],
            size=9,
            symbol="o",
            brush=pg.mkBrush("#fff59d"),
            pen=pg.mkPen("#111111", width=0.8),
            pxMode=True,
            on_drag=lambda scene_pos, plot_key=key, tip=data_tip: self._drag_data_tip_to_scene_pos(
                plot_key, tip, scene_pos
            ),
            on_context_menu=lambda screen_pos, plot_key=key, tip=data_tip: self._show_data_tip_menu(
                plot_key, tip, screen_pos
            ),
        )
        point.setZValue(DATA_TIP_Z + 1)
        text = DataTipText(
            text=f"X {tip_x:.6g}\nY {tip_y:.6g}",
            color="#111111",
            anchor=self._data_tip_anchor_for_plot_point(key, plot_x, plot_y),
            fill=pg.mkBrush(255, 245, 157, 230),
            border=pg.mkPen("#111111", width=0.8),
            on_context_menu=lambda screen_pos, plot_key=key, tip=data_tip: self._show_data_tip_menu(
                plot_key, tip, screen_pos
            ),
            on_drag=lambda scene_pos, plot_key=key, tip=data_tip: self._drag_data_tip_label_to_scene_pos(
                plot_key, tip, scene_pos
            ),
        )
        text.setZValue(DATA_TIP_Z + 2)
        text.setPos(plot_x, plot_y)
        plot.addItem(point)
        plot.addItem(text)
        data_tip["point"] = point
        data_tip["text"] = text
        self._data_tip_items[key].append(data_tip)
        self.statusBar().showMessage(
            f"{key.title()} data tip on {trace_name or '--'}: x={tip_x:.4g}, y={tip_y:.4g}"
        )
        return True

    def _clear_data_tips(self, key: str) -> None:
        plot = self._plot_widget_for_key(key)
        for data_tip in self._data_tip_items[key]:
            plot.removeItem(data_tip["point"])
            plot.removeItem(data_tip["text"])
        self._data_tip_items[key].clear()

    def _clear_all_data_tips(self) -> None:
        self._clear_data_tips("top")
        self._clear_data_tips("bottom")
        self.statusBar().showMessage("Cleared data tips")

    def _delete_data_tip(self, key: str, data_tip: dict[str, object]) -> bool:
        if data_tip not in self._data_tip_items[key]:
            return False
        plot = self._plot_widget_for_key(key)
        plot.removeItem(data_tip["point"])
        plot.removeItem(data_tip["text"])
        self._data_tip_items[key].remove(data_tip)
        self.statusBar().showMessage(f"Deleted {key} data tip")
        return True

    def _show_data_tip_menu(self, key: str, data_tip: dict[str, object], screen_pos) -> None:
        self._suppress_plot_context_menu_once()
        menu = QtWidgets.QMenu(self)
        delete_this = menu.addAction("删除当前标注")
        delete_all = menu.addAction("删除全部标注")
        action = menu.exec(QtCore.QPoint(int(screen_pos.x()), int(screen_pos.y())))
        if action is delete_this:
            self._delete_data_tip(key, data_tip)
        elif action is delete_all:
            self._clear_all_data_tips()

    def _suppress_plot_context_menu_once(self) -> None:
        self._suppress_next_plot_context_menu = True

    @staticmethod
    def _mouse_button_name(button) -> str:
        if button == QtCore.Qt.LeftButton:
            return "left"
        if button == QtCore.Qt.RightButton:
            return "right"
        return "other"

    def _set_active_trace(self, key: str, trace_name: str | None) -> None:
        if not trace_name:
            return
        self._active_trace_names[key] = trace_name
        combo = self._trace_combo_for_key(key)
        combo_index = combo.findData(trace_name)
        if combo_index >= 0 and combo.currentIndex() != combo_index:
            combo.blockSignals(True)
            combo.setCurrentIndex(combo_index)
            combo.blockSignals(False)
        strip_combo = self.top_trace_strip_combo if key == "top" else self.bottom_trace_strip_combo
        strip_index = strip_combo.findData(trace_name)
        if strip_index >= 0 and strip_combo.currentIndex() != strip_index:
            strip_combo.blockSignals(True)
            strip_combo.setCurrentIndex(strip_index)
            strip_combo.blockSignals(False)
        self._refresh_curve_pens(key)
        self._refresh_markers(key)
        self._update_marker_readout(key)

    def _set_active_marker(self, key: str, marker_index: int) -> None:
        self._active_marker_index[key] = marker_index
        self.statusBar().showMessage(f"{key.title()} active marker: {'A' if marker_index == 0 else 'B'}")

    def _clear_marker_pair(self, key: str) -> None:
        self._marker_positions[key] = [None, None]
        self._mark_enabled[key] = False
        self._set_mark_button_checked(key, False)
        self._clear_marker_history(key)
        self._refresh_markers(key)
        self._update_marker_readout(key)
        self.statusBar().showMessage(f"Cleared {key} markers")

    def _toggle_mark_at_cursor(self, key: str) -> bool:
        if self._mark_enabled.get(key, False):
            self._mark_enabled[key] = False
            self._marker_positions[key] = [None, None]
            self._set_mark_button_checked(key, False)
            if not any(self._mark_enabled.values()):
                self._markers_enabled = False
                if hasattr(self, "markers_action"):
                    self.markers_action.blockSignals(True)
                    self.markers_action.setChecked(False)
                    self.markers_action.blockSignals(False)
            self._refresh_markers(key)
            self._update_marker_readout(key)
            self.statusBar().showMessage(f"{key.title()} mark off")
            return False

        cursor = self._cursor_positions.get(key)
        if cursor is None:
            trace_name, curve = self._selected_curve(key)
            if curve is None:
                self.statusBar().showMessage(f"No {key} cursor position is available to mark")
                return False
            x_data, y_data = curve
            if len(x_data) == 0 or len(y_data) == 0:
                self.statusBar().showMessage(f"No {key} samples are available to mark")
                return False
            cursor = (float(x_data[0]), float(y_data[0]))
            self._set_cursor_position(key, cursor[0], cursor[1], trace_name, announce=False)

        self._markers_enabled = True
        self._mark_enabled[key] = True
        self._set_mark_button_checked(key, True)
        if hasattr(self, "markers_action"):
            self.markers_action.blockSignals(True)
            self.markers_action.setChecked(True)
            self.markers_action.blockSignals(False)
        self._marker_positions[key] = [cursor[0], cursor[0]]
        self._active_marker_index[key] = 1
        self._refresh_markers(key)
        self._update_marker_readout(key)
        self.statusBar().showMessage(
            f"{key.title()} mark set at x={cursor[0]:.4g}, y={cursor[1]:.4g}"
        )
        return True

    def _place_marker(self, key: str, marker_index: int, click_x: float, click_y: float) -> bool:
        nearest_trace = self._nearest_trace_name(key, click_x, click_y)
        if nearest_trace:
            self._set_active_trace(key, nearest_trace)
        if not self._markers_enabled:
            self._toggle_markers(True)
        marker_x, marker_y = self._nearest_curve_point_2d(key, click_x, click_y)
        if marker_x is None:
            marker_x, marker_y = self._nearest_curve_point(key, click_x)
        if marker_x is None:
            return False
        self._set_active_marker(key, marker_index)
        self._marker_positions[key][marker_index] = marker_x
        self._marker_next_index[key] = 1 - marker_index
        self._refresh_markers(key)
        self._update_marker_readout(key)
        trace_name = self._active_trace_names.get(key) or "--"
        self.statusBar().showMessage(
            f"{key.title()} marker {'A' if marker_index == 0 else 'B'} on {trace_name}: "
            f"x={marker_x:.4g}, y={0.0 if marker_y is None else marker_y:.4g}"
        )
        return True

    def _attach_marker_tracking(self, plot, key: str) -> None:
        def _handle_click(event):
            if not plot.sceneBoundingRect().contains(event.scenePos()):
                return
            self._set_active_plot_key(key)
            mouse_point = plot.getPlotItem().vb.mapSceneToView(event.scenePos())
            click_x = self._x_from_plot_coord(key, float(mouse_point.x()))
            click_y = self._y_from_plot_coord(key, float(mouse_point.y()))
            button_name = self._mouse_button_name(event.button())
            nearest_trace = self._nearest_trace_name(key, click_x, click_y)
            if nearest_trace:
                self._set_active_trace(key, nearest_trace)
            if button_name == "right":
                event.accept()
                local_pos = plot.mapFromScene(event.scenePos())
                self._show_plot_context_menu(
                    plot,
                    key,
                    QtCore.QPoint(int(local_pos.x()), int(local_pos.y())),
                )
                return
            if button_name == "left":
                if self._data_tip_enabled:
                    self._place_data_tip(key, click_x, click_y)
                    return
                self._move_cursor_to_point(key, click_x, click_y)

        plot.scene().sigMouseClicked.connect(_handle_click)

    def _handle_marker_line_drag(self, key: str, marker_index: int, line) -> None:
        if not self._markers_enabled or not line.isVisible():
            return
        marker_x, _marker_y = self._nearest_curve_point(
            key, self._x_from_plot_coord(key, float(line.value()))
        )
        if marker_x is None:
            return
        self._marker_positions[key][marker_index] = marker_x
        marker_plot_x = self._x_to_plot_coord(key, marker_x)
        if abs(float(line.value()) - marker_plot_x) > 1e-12:
            line.blockSignals(True)
            line.setValue(marker_plot_x)
            line.blockSignals(False)
        self._set_active_marker(key, marker_index)
        self._refresh_markers(key)
        self._update_marker_readout(key)

    def _axis_label_for(self, display_mode: str, value_mode: str) -> tuple[str, str]:
        value_label = self._value_label_for_mode(display_mode, value_mode)
        channel_units = self._active_channel_units()
        displayed_units = self._displayed_channel_units(channel_units)
        response_units = self._active_response_units(channel_units)
        reference_unit = self._reference_unit(channel_units)
        displayed_label = self._join_units(displayed_units)
        response_label = self._join_units(response_units)
        if display_mode == "time":
            return ("Seconds", displayed_label)
        if display_mode == "cumulative_psd":
            return ("Hertz", f"3 sigma ({displayed_label})")
        if display_mode == "autospectrum":
            if value_mode in {"dB", "dB_per_sqrt_hz"}:
                db_refs = self._active_db_refs()
                if len(db_refs) == 1:
                    unit = displayed_label if displayed_label else "Volts"
                    return ("Hertz", f"{value_label} (0dB={db_refs[0]:.6g} {unit})")
            return ("Hertz", f"{value_label} ({displayed_label})")
        if display_mode == "fft":
            return ("Hertz", f"{value_label} ({displayed_label})")
        if display_mode == "frf":
            if value_mode == "nyquist":
                return (
                    f"real ({response_label})/{reference_unit}",
                    f"imag ({response_label})/{reference_unit}",
                )
            return ("Hertz", f"{value_label} ({response_label})/{reference_unit}")
        if display_mode == "coherence":
            return ("Hertz", "Coherence")
        if display_mode == "foundation_vibration":
            return ("Third-octave center frequency (Hz)", "RMS velocity (um/s)")
        if display_mode == "dynamic_stiffness":
            return ("Hertz", "Magnitude (N/m)")
        if display_mode == "cross_spectrum":
            if value_mode == "nyquist":
                return (
                    f"real ({response_label})*{reference_unit}",
                    f"imag ({response_label})*{reference_unit}",
                )
            return ("Hertz", f"{value_label} ({response_label})*{reference_unit}")
        if display_mode == "impulse_response":
            return ("Seconds", f"{value_label} ({response_label})/{reference_unit}")
        if display_mode in {"auto_correlation", "cross_correlation"}:
            if display_mode == "auto_correlation":
                return ("Seconds", f"{value_label} ({response_label} ^2)")
            return ("Seconds", f"{value_label} ({response_label})*{reference_unit}")
        return ("X", "Y")

    @staticmethod
    def _join_units(units: list[str]) -> str:
        unique_units = []
        for unit in units:
            if unit and unit not in unique_units:
                unique_units.append(unit)
        return ",".join(unique_units) if unique_units else "Volts"

    @staticmethod
    def _unit_from_channel(channel: ChannelConfig) -> str:
        return channel.engineering_unit.strip() if channel.engineering_unit.strip() else "Volts"

    def _active_channel_units(self) -> dict[str, str]:
        if hasattr(self, "channel_table"):
            units = {}
            for row in range(self.channel_table.rowCount()):
                if self.channel_table.item(row, 0).checkState() != QtCore.Qt.Checked:
                    continue
                name = self.channel_table.item(row, 1).text()
                unit = self.channel_table.item(row, 8).text().strip() or "Volts"
                units[name] = unit
            return units
        return {
            channel.name: self._unit_from_channel(channel)
            for channel in self.controller.state.session.ai_channels
            if channel.enabled
        }

    def _active_response_units(self, channel_units: dict[str, str]) -> list[str]:
        responses = self._active_response_names()
        if not responses:
            responses = [
                channel.name
                for channel in self.controller.state.session.ai_channels
                if channel.enabled
            ]
        return [channel_units.get(name, "Volts") for name in responses if name in channel_units]

    def _displayed_channel_units(self, channel_units: dict[str, str]) -> list[str]:
        if hasattr(self, "channel_table"):
            return [
                channel_units.get(self.channel_table.item(row, 1).text(), "Volts")
                for row in range(self.channel_table.rowCount())
                if self.channel_table.item(row, 0).checkState() == QtCore.Qt.Checked
            ]
        return [
            channel_units.get(channel.name, "Volts")
            for channel in self.controller.state.session.ai_channels
            if channel.enabled
        ]

    def _active_response_names(self) -> list[str]:
        if hasattr(self, "response_channel_list"):
            selected = [item.text() for item in self.response_channel_list.selectedItems()]
            if selected:
                return selected
        return list(self.controller.state.session.acquisition.response_channels)

    def _reference_unit(self, channel_units: dict[str, str]) -> str:
        if hasattr(self, "reference_channel_combo"):
            reference = self.reference_channel_combo.currentText().strip()
        else:
            reference = self.controller.state.session.acquisition.reference_channel
        return channel_units.get(reference, "Volts")

    def _active_db_refs(self) -> list[float]:
        refs = []
        if hasattr(self, "channel_table"):
            for row in range(self.channel_table.rowCount()):
                if self.channel_table.item(row, 0).checkState() == QtCore.Qt.Checked:
                    refs.append(float(self.channel_table.item(row, 13).text()))
        else:
            for channel in self.controller.state.session.ai_channels:
                if channel.enabled:
                    refs.append(channel.db_reference)
        unique_refs = []
        for ref in refs:
            if ref not in unique_refs:
                unique_refs.append(ref)
        return unique_refs

    @staticmethod
    def _value_label_for_mode(display_mode: str, value_mode: str) -> str:
        if value_mode == "dB_per_sqrt_hz":
            return "dB/rt(Hz)"
        if value_mode == "linear":
            return "rms" if display_mode == "autospectrum" else "mag"
        if value_mode == "power":
            return "rms^2"
        if value_mode == "linear_per_sqrt_hz":
            return "rms/rt(Hz)"
        if value_mode == "power_per_hz":
            return "rms^2/Hz"
        if value_mode == "log_linear":
            return "Log rms"
        if value_mode == "log_linear_per_sqrt_hz":
            return "Log rms/rt(Hz)"
        if value_mode == "log_power_per_hz":
            return "Log rms^2/Hz"
        if value_mode == "log_pk":
            return "Log pk"
        if value_mode == "log_p2p":
            return "Log p-p"
        if value_mode == "phase_u":
            return "phase u (degrees)"
        if value_mode == "phase":
            return "phase (degrees)"
        if value_mode == "log_mag":
            return "log mag"
        return value_mode

    @staticmethod
    def _display_mode(combo: QtWidgets.QComboBox) -> str:
        data = combo.currentData()
        return str(data) if data else combo.currentText()

    def _effective_display_mode_for_key(self, key: str) -> str:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        if display_mode == "advanced":
            return self._value_mode(self._value_combo_for_key(key))
        return display_mode

    @staticmethod
    def _value_mode(combo: QtWidgets.QComboBox) -> str:
        data = combo.currentData()
        return str(data) if data else combo.currentText()

    @staticmethod
    def _current_combo_value(combo: QtWidgets.QComboBox) -> str:
        data = combo.currentData()
        return str(data) if data is not None else combo.currentText()

    def _update_axis_labels(self) -> None:
        if not hasattr(self, "top_plot") or not hasattr(self, "bottom_plot"):
            return
        if hasattr(self, "axis_labels_action") and not self.axis_labels_action.isChecked():
            self.top_plot.setLabel("bottom", "")
            self.top_plot.setLabel("left", "")
            self.bottom_plot.setLabel("bottom", "")
            self.bottom_plot.setLabel("left", "")
            return
        top_x, top_y = self._axis_label_for(
            self._effective_display_mode_for_key("top"), self._value_mode(self.top_value_mode_combo)
        )
        bottom_x, bottom_y = self._axis_label_for(
            self._effective_display_mode_for_key("bottom"),
            self._value_mode(self.bottom_value_mode_combo),
        )
        self.top_plot.setLabel("bottom", top_x)
        self.top_plot.setLabel("left", top_y)
        self.bottom_plot.setLabel("bottom", bottom_x)
        self.bottom_plot.setLabel("left", bottom_y)

    def _build_toolbar(self):
        container = QtWidgets.QWidget()
        container.setObjectName("topToolbar")
        container.setStyleSheet(self._toolbar_stylesheet(self._theme()))
        layout = QtWidgets.QHBoxLayout(container)
        layout.setContentsMargins(8, 6, 8, 6)
        layout.setSpacing(6)

        def _divider() -> QtWidgets.QFrame:
            line = QtWidgets.QFrame()
            line.setObjectName("toolbarDivider")
            line.setFrameShape(QtWidgets.QFrame.NoFrame)
            line.setFixedWidth(1)
            return line

        self.backend_combo = QtWidgets.QComboBox()
        self.backend_combo.addItems(["simulated", "ni", "netdaq", "replay"])
        self.backend_combo.currentTextChanged.connect(self._backend_changed)
        self.device_combo = QtWidgets.QComboBox()
        self.device_combo.currentIndexChanged.connect(lambda _index: self._update_window_title())
        self.refresh_devices_button = QtWidgets.QPushButton("刷新")
        self.refresh_devices_button.setToolTip("刷新设备")
        self.refresh_devices_button.clicked.connect(self.refresh_devices_async)
        self.open_vna_button = QtWidgets.QPushButton("打开")
        self.open_vna_button.setToolTip("打开旧版 VNA 并应用配置/数据")
        self.toolbar_data_tip_button = QtWidgets.QPushButton("数据标注")
        self.toolbar_data_tip_button.setToolTip("切换 MATLAB 风格数据标注")
        self.toolbar_data_tip_button.setCheckable(True)
        self.toolbar_data_tip_button.toggled.connect(self._toggle_data_tips)
        self.start_button = QtWidgets.QPushButton("瞬时")
        self.start_button.setToolTip("瞬时采集")
        self.avg_button = QtWidgets.QPushButton("平均")
        self.record_button = QtWidgets.QPushButton("连续记录")
        self.record_button.setToolTip("连续记录时域数据到高速二进制文件")
        self.stop_button = QtWidgets.QPushButton("停止")
        self.stop_button.setObjectName("dangerButton")
        set_button_role(self.stop_button, "danger")
        self.stop_button.setEnabled(False)
        self.export_button = QtWidgets.QPushButton("导出")
        self.export_button.setToolTip("导出当前测量")
        self.save_session_button = QtWidgets.QPushButton("保存")
        self.save_session_button.setToolTip("保存 VNA")
        self.load_session_button = QtWidgets.QPushButton("加载")
        self.load_session_button.setToolTip("加载会话")
        self.import_legacy_button = QtWidgets.QPushButton("导入")
        self.import_legacy_button.setToolTip("导入 VNA")
        self.controls_button = QtWidgets.QToolButton()
        self.controls_button.setText("控件")
        self.controls_button.setCheckable(True)
        self.controls_button.setChecked(True)
        self.controls_button.toggled.connect(self._toggle_control_panel)
        self.condition_button = QtWidgets.QToolButton()
        self.condition_button.setText("工况")
        self.condition_button.setCheckable(True)
        self.condition_button.setToolTip("编辑当前测试编号对应的工况说明")
        self.condition_button.toggled.connect(self._toggle_condition_panel)
        self.start_button.clicked.connect(self._start_acquisition)
        self.avg_button.clicked.connect(self._start_average_acquisition)
        self.record_button.clicked.connect(self._start_continuous_recording)
        self.stop_button.clicked.connect(self._stop_acquisition)
        self.export_button.clicked.connect(self._export_data)
        self.save_session_button.clicked.connect(self._save_session)
        self.load_session_button.clicked.connect(self._load_session)
        self.import_legacy_button.clicked.connect(self._import_legacy_vna)
        self.open_vna_button.clicked.connect(self._import_legacy_vna)

        set_button_role(self.start_button, "primary")
        set_button_role(self.avg_button, "primary")
        set_button_role(self.record_button, "secondary")
        set_button_role(self.open_vna_button, "secondary")
        set_button_role(self.save_session_button, "secondary")
        set_button_role(self.toolbar_data_tip_button, "secondary")
        set_button_role(self.controls_button, "secondary")
        set_button_role(self.condition_button, "secondary")

        groups = (
            (self.controls_button, self.condition_button),
            (self.open_vna_button, self.save_session_button, self.toolbar_data_tip_button),
            (self.start_button, self.avg_button, self.record_button, self.stop_button),
        )
        for group_index, group in enumerate(groups):
            if group_index:
                layout.addWidget(_divider())
            for widget in group:
                if isinstance(widget, (QtWidgets.QPushButton, QtWidgets.QToolButton)):
                    self._fit_button_text(widget)
                layout.addWidget(widget)
        layout.addStretch(1)
        scroll_area = QtWidgets.QScrollArea()
        scroll_area.setWidget(container)
        scroll_area.setWidgetResizable(True)
        scroll_area.setFrameShape(QtWidgets.QFrame.NoFrame)
        scroll_area.setHorizontalScrollBarPolicy(QtCore.Qt.ScrollBarAsNeeded)
        scroll_area.setVerticalScrollBarPolicy(QtCore.Qt.ScrollBarAlwaysOff)
        scroll_area.setSizePolicy(QtWidgets.QSizePolicy.Expanding, QtWidgets.QSizePolicy.Fixed)
        self.toolbar_scroll_area = scroll_area
        self.toolbar_container = container
        self._refresh_toolbar_size()
        return scroll_area

    def _refresh_toolbar_size(self) -> None:
        if not hasattr(self, "toolbar_scroll_area") or not hasattr(self, "toolbar_container"):
            return
        self.toolbar_container.adjustSize()
        height = max(36, self.toolbar_container.sizeHint().height() + 6)
        self.toolbar_scroll_area.setFixedHeight(height)
        if hasattr(self, "average_progress"):
            self._position_average_progress()

    @staticmethod
    def _fit_button_text(button) -> None:
        metrics = button.fontMetrics()
        # Extra room for Chinese glyphs + QSS horizontal padding.
        width = metrics.horizontalAdvance(button.text()) + 22
        button.setMinimumWidth(max(48, width))
        button.setSizePolicy(QtWidgets.QSizePolicy.Minimum, QtWidgets.QSizePolicy.Fixed)

    def _build_display_strip(self):
        layout = QtWidgets.QHBoxLayout()
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(6)
        for widget in (
            self.top_display_strip_combo,
            self.bottom_display_strip_combo,
            self.top_value_strip_combo,
            self.bottom_value_strip_combo,
            self.top_trace_strip_combo,
            self.bottom_trace_strip_combo,
        ):
            widget.setMinimumWidth(90)
        layout.addWidget(QtWidgets.QLabel("Upper"))
        layout.addWidget(self.top_display_strip_combo)
        layout.addWidget(self.top_value_strip_combo)
        layout.addWidget(self.top_trace_strip_combo)
        layout.addSpacing(16)
        layout.addWidget(QtWidgets.QLabel("Lower"))
        layout.addWidget(self.bottom_display_strip_combo)
        layout.addWidget(self.bottom_value_strip_combo)
        layout.addWidget(self.bottom_trace_strip_combo)
        layout.addStretch(1)
        return layout

    def _build_top_control_strip(self) -> QtWidgets.QTabWidget:
        self.top_control_tabs = QtWidgets.QTabWidget()
        self.top_control_tabs.setParent(self)
        self.top_control_tabs.setObjectName("topControlTabs")
        self.top_control_tabs.setDocumentMode(True)
        self.top_control_tabs.setUsesScrollButtons(True)
        self.top_control_tabs.setMaximumHeight(172)
        self.excitation_setup_page = self._build_excitation_tab(compact=True)
        self.modal_setup_page = self._build_modal_tab(compact=True)
        self.display_setup_page = self._build_display_controls(compact=True)
        self.top_control_tabs.addTab(self.excitation_setup_page, "激励")
        self.top_control_tabs.addTab(self.modal_setup_page, "模态")
        self.top_control_tabs.addTab(self.display_setup_page, "显示")
        self.top_control_tabs.hide()
        return self.top_control_tabs

    def _build_display_controls(self, compact: bool = False):
        container = QtWidgets.QWidget()
        layout = QtWidgets.QVBoxLayout(container)
        layout.setContentsMargins(4, 4, 4, 4)
        layout.setSpacing(4)
        self.layout_mode_combo = QtWidgets.QComboBox()
        self.layout_mode_combo.addItems(["dual", "single"])
        self.layout_mode_combo.currentTextChanged.connect(self._update_plot_layout)
        self.overlay_checkbox = QtWidgets.QCheckBox("Overlay")
        self.overlay_checkbox.toggled.connect(self._overlay_toggled)
        self.reference_channel_combo = QtWidgets.QComboBox()
        self.response_channel_list = QtWidgets.QListWidget()
        self.response_channel_list.setSelectionMode(
            QtWidgets.QAbstractItemView.MultiSelection
        )
        self.top_display_combo = QtWidgets.QComboBox()
        self.bottom_display_combo = QtWidgets.QComboBox()
        self.top_value_mode_combo = QtWidgets.QComboBox()
        self.bottom_value_mode_combo = QtWidgets.QComboBox()
        self.top_xscale_combo = QtWidgets.QComboBox()
        self.bottom_xscale_combo = QtWidgets.QComboBox()
        self.top_yscale_combo = QtWidgets.QComboBox()
        self.bottom_yscale_combo = QtWidgets.QComboBox()
        self.top_trace_combo = QtWidgets.QComboBox()
        self.bottom_trace_combo = QtWidgets.QComboBox()
        self.top_trace_list = QtWidgets.QListWidget()
        self.bottom_trace_list = QtWidgets.QListWidget()
        for trace_list in (self.top_trace_list, self.bottom_trace_list):
            trace_list.setSelectionMode(QtWidgets.QAbstractItemView.NoSelection)
            trace_list.setFixedHeight(self._trace_list_height(4))
            trace_list.setVerticalScrollBarPolicy(QtCore.Qt.ScrollBarAlwaysOff)
            trace_list.setHorizontalScrollBarPolicy(QtCore.Qt.ScrollBarAlwaysOff)
            trace_list.setUniformItemSizes(True)
            font = trace_list.font()
            font.setPointSize(max(8, font.pointSize() - 1))
            trace_list.setFont(font)
            trace_list.setStyleSheet(self._trace_list_stylesheet(self._theme()))
        self.top_xscale_combo.addItems(["linear", "log"])
        self.bottom_xscale_combo.addItems(["linear", "log"])
        self.top_yscale_combo.addItems(["linear", "log"])
        self.bottom_yscale_combo.addItems(["linear", "log"])
        for label, mode in self.DISPLAY_MODE_ITEMS:
            self.top_display_combo.addItem(label, mode)
            self.bottom_display_combo.addItem(label, mode)
            self.top_display_strip_combo.addItem(label, mode)
            self.bottom_display_strip_combo.addItem(label, mode)
        self.top_display_combo.setCurrentText("y(t)")
        self.bottom_display_combo.setCurrentText("xfer")
        self.top_display_strip_combo.setCurrentText("y(t)")
        self.bottom_display_strip_combo.setCurrentText("xfer")
        self.top_display_combo.currentTextChanged.connect(
            lambda _mode: self._sync_value_mode_options(
                self.top_value_mode_combo, self._display_mode(self.top_display_combo)
            )
        )
        self.bottom_display_combo.currentTextChanged.connect(
            lambda _mode: self._sync_value_mode_options(
                self.bottom_value_mode_combo, self._display_mode(self.bottom_display_combo)
            )
        )
        self.top_display_combo.currentTextChanged.connect(
            self.top_display_strip_combo.setCurrentText
        )
        self.bottom_display_combo.currentTextChanged.connect(
            self.bottom_display_strip_combo.setCurrentText
        )
        self.top_display_strip_combo.currentTextChanged.connect(
            self.top_display_combo.setCurrentText
        )
        self.bottom_display_strip_combo.currentTextChanged.connect(
            self.bottom_display_combo.setCurrentText
        )
        self.top_display_combo.currentTextChanged.connect(
            lambda _value: self._display_mode_changed("top")
        )
        self.bottom_display_combo.currentTextChanged.connect(
            lambda _value: self._display_mode_changed("bottom")
        )
        self.top_value_mode_combo.currentTextChanged.connect(
            lambda _value: self._value_mode_changed("top")
        )
        self.bottom_value_mode_combo.currentTextChanged.connect(
            lambda _value: self._value_mode_changed("bottom")
        )
        self.top_xscale_combo.currentTextChanged.connect(
            lambda _value: self._refresh_current_measurement_view()
        )
        self.bottom_xscale_combo.currentTextChanged.connect(
            lambda _value: self._refresh_current_measurement_view()
        )
        self.top_yscale_combo.currentTextChanged.connect(
            lambda _value: self._refresh_current_measurement_view()
        )
        self.bottom_yscale_combo.currentTextChanged.connect(
            lambda _value: self._refresh_current_measurement_view()
        )
        self.top_trace_combo.currentIndexChanged.connect(
            lambda _index: self._trace_combo_selection_changed("top")
        )
        self.bottom_trace_combo.currentIndexChanged.connect(
            lambda _index: self._trace_combo_selection_changed("bottom")
        )
        self.top_value_mode_combo.currentTextChanged.connect(
            self.top_value_strip_combo.setCurrentText
        )
        self.bottom_value_mode_combo.currentTextChanged.connect(
            self.bottom_value_strip_combo.setCurrentText
        )
        self.top_value_strip_combo.currentTextChanged.connect(
            lambda text: self._sync_value_combo_from_strip(self.top_value_mode_combo, text)
        )
        self.bottom_value_strip_combo.currentTextChanged.connect(
            lambda text: self._sync_value_combo_from_strip(self.bottom_value_mode_combo, text)
        )
        self.top_trace_combo.currentIndexChanged.connect(
            lambda _index: self._sync_trace_strip_from_combo("top")
        )
        self.bottom_trace_combo.currentIndexChanged.connect(
            lambda _index: self._sync_trace_strip_from_combo("bottom")
        )
        self.top_trace_strip_combo.currentIndexChanged.connect(
            lambda _index: self._sync_trace_combo_from_strip("top")
        )
        self.bottom_trace_strip_combo.currentIndexChanged.connect(
            lambda _index: self._sync_trace_combo_from_strip("bottom")
        )
        self.top_trace_list.itemChanged.connect(
            lambda _item: self._trace_visibility_changed("top")
        )
        self.bottom_trace_list.itemChanged.connect(
            lambda _item: self._trace_visibility_changed("bottom")
        )
        self.device_info_label = QtWidgets.QLabel("Device: n/a")
        self.run_info_label = QtWidgets.QLabel("State: idle")
        self.top_cursor_label = QtWidgets.QLabel("Top Cursor: --")
        self.bottom_cursor_label = QtWidgets.QLabel("Bottom Cursor: --")
        self.top_marker_label = QtWidgets.QLabel("Top Marker: off")
        self.bottom_marker_label = QtWidgets.QLabel("Bottom Marker: off")
        self.top_marker_fields = self._build_marker_fields("Top")
        self.bottom_marker_fields = self._build_marker_fields("Bottom")
        self.response_channel_list.setMaximumHeight(120)
        self.response_channel_list.setMinimumWidth(120)

        controls_tabs = QtWidgets.QTabWidget()
        controls_tabs.setDocumentMode(True)
        controls_tabs.setUsesScrollButtons(True)
        controls_tabs.setSizePolicy(
            QtWidgets.QSizePolicy.Expanding,
            QtWidgets.QSizePolicy.Fixed if compact else QtWidgets.QSizePolicy.Expanding,
        )

        display_page = QtWidgets.QWidget()
        display_layout = QtWidgets.QVBoxLayout(display_page)
        display_layout.setContentsMargins(6, 6, 6, 6)
        display_layout.setSpacing(6)
        display_row = QtWidgets.QHBoxLayout() if compact else None
        top_display_panel = self._build_display_panel(
            "Top Display",
            self.top_display_combo,
            self.top_value_mode_combo,
            self.top_xscale_combo,
            self.top_yscale_combo,
            self.top_trace_combo,
        )
        bottom_display_panel = self._build_display_panel(
            "Bottom Display",
            self.bottom_display_combo,
            self.bottom_value_mode_combo,
            self.bottom_xscale_combo,
            self.bottom_yscale_combo,
            self.bottom_trace_combo,
        )
        if display_row is not None:
            display_row.addWidget(top_display_panel)
            display_row.addWidget(bottom_display_panel)
            display_layout.addLayout(display_row)
        else:
            display_layout.addWidget(top_display_panel)
            display_layout.addWidget(bottom_display_panel)
        if not compact:
            display_layout.addStretch(1)
        controls_tabs.addTab(display_page, "Displays")

        cursor_page = QtWidgets.QWidget()
        cursor_layout = QtWidgets.QVBoxLayout(cursor_page)
        cursor_layout.setContentsMargins(6, 6, 6, 6)
        cursor_layout.setSpacing(6)
        readout_row = QtWidgets.QHBoxLayout()
        readout_row.addWidget(self.top_cursor_label)
        readout_row.addWidget(self.bottom_cursor_label)
        readout_row.addWidget(self.top_marker_label)
        readout_row.addWidget(self.bottom_marker_label)
        readout_row.addStretch(1)
        cursor_layout.addLayout(readout_row)
        cursor_layout.addWidget(
            QtWidgets.QLabel(
                "Cursor: left-click selects/moves on the trace; Mark fixes a delta reference; right-click opens scale menu"
            )
        )

        marker_row = QtWidgets.QHBoxLayout()
        marker_row.addWidget(self._build_marker_panel("Top", self.top_marker_fields))
        marker_row.addWidget(self._build_marker_panel("Bottom", self.bottom_marker_fields))
        marker_row.addStretch(1)
        cursor_layout.addLayout(marker_row)
        cursor_layout.addStretch(1)
        controls_tabs.addTab(cursor_page, "Cursor")

        if not compact:
            overview_page = QtWidgets.QWidget()
            overview_layout = QtWidgets.QVBoxLayout(overview_page)
            overview_layout.setContentsMargins(6, 6, 6, 6)
            overview_layout.setSpacing(6)
            overview_layout.addWidget(self._build_general_panel())
            overview_layout.addWidget(self._build_routing_panel())
            overview_layout.addWidget(self._build_status_panel())
            overview_layout.addStretch(1)
            controls_tabs.insertTab(0, overview_page, "Overview")
            controls_tabs.setCurrentIndex(0)
        layout.addWidget(controls_tabs)
        self._sync_value_mode_options(self.top_value_mode_combo, self._display_mode(self.top_display_combo))
        self._sync_value_mode_options(self.bottom_value_mode_combo, self._display_mode(self.bottom_display_combo))
        self._apply_default_value_mode("top")
        self._apply_default_value_mode("bottom")
        self._apply_default_axis_modes("top")
        self._apply_default_axis_modes("bottom")
        self._update_axis_labels()
        self._set_marker_fields(self.top_marker_fields, "off")
        self._set_marker_fields(self.bottom_marker_fields, "off")
        return container

    def _toggle_control_panel(self, visible: bool) -> None:
        if visible:
            self._set_left_panel_mode("controls")
        elif self._left_panel_mode != "conditions":
            self._set_left_panel_mode("hidden")

    def _toggle_condition_panel(self, visible: bool) -> None:
        if visible:
            self._set_left_panel_mode("conditions")
        else:
            self._set_left_panel_mode("hidden")

    def _set_left_panel_mode(self, mode: str) -> None:
        if mode not in {"controls", "conditions", "hidden"}:
            mode = "controls"
        self._left_panel_mode = mode
        self._controls_visible = mode == "controls"
        if hasattr(self, "controls_button"):
            self.controls_button.blockSignals(True)
            self.controls_button.setChecked(mode == "controls")
            self.controls_button.blockSignals(False)
        if hasattr(self, "condition_button"):
            self.condition_button.blockSignals(True)
            self.condition_button.setChecked(mode == "conditions")
            self.condition_button.blockSignals(False)
        if hasattr(self, "control_panel_action"):
            self.control_panel_action.blockSignals(True)
            self.control_panel_action.setChecked(mode == "controls")
            self.control_panel_action.blockSignals(False)
        if not hasattr(self, "main_splitter"):
            return
        if mode == "hidden":
            current_sizes = self.main_splitter.sizes()
            if len(current_sizes) == 2 and current_sizes[0] > 0:
                self._controls_last_sizes = current_sizes
            self.main_splitter.setSizes([0, 1])
            self.statusBar().showMessage("左侧栏已隐藏")
            return
        if hasattr(self, "left_panel"):
            target = self.condition_panel if mode == "conditions" else self.controls_panel
            self.left_panel.setCurrentWidget(target)
        if mode == "conditions":
            self._refresh_condition_panel()
        sizes = self._controls_last_sizes
        if len(sizes) != 2 or sizes[0] <= 0:
            sizes = [430, 970]
        self.main_splitter.setSizes(sizes)
        self.statusBar().showMessage("工况面板已显示" if mode == "conditions" else "Control panel shown")

    def _condition_context_path(self) -> Path | None:
        return self._current_source_path

    def _condition_folder(self) -> Path | None:
        path = self._condition_context_path()
        return path.parent if path is not None else None

    def _read_condition_readme_text(self) -> str:
        folder = self._condition_folder()
        if folder is None:
            return ""
        try:
            return read_condition_readme(folder)
        except OSError:
            return ""

    def _refresh_condition_panel(self) -> None:
        if not hasattr(self, "condition_edit"):
            return
        path = self._condition_context_path()
        number = condition_number_from_path(path)
        readme_text = self._read_condition_readme_text()
        condition = condition_for_number(readme_text, number) if number else None
        if condition is None:
            condition = self.session_notes_edit.toPlainText() if hasattr(self, "session_notes_edit") else self.session.notes
        self._condition_loading = True
        try:
            self.condition_file_label.setText(path.name if path is not None else "未保存")
            self.condition_file_label.setToolTip(str(path) if path is not None else "")
            self.condition_number_label.setText(number or "--")
            self.condition_edit.setPlainText(condition or "")
            self.condition_readme_preview.setPlainText(readme_text)
            self._condition_edit_dirty = False
            self._condition_preview_dirty = False
        finally:
            self._condition_loading = False

    def _condition_text_changed(self) -> None:
        if self._condition_loading:
            return
        self._condition_edit_dirty = True
        if hasattr(self, "session_notes_edit"):
            self.session_notes_edit.setPlainText(self.condition_edit.toPlainText())

    def _condition_preview_changed(self) -> None:
        if self._condition_loading:
            return
        self._condition_preview_dirty = True

    def _apply_condition_notes(self) -> None:
        condition = self.condition_edit.toPlainText() if hasattr(self, "condition_edit") else ""
        if hasattr(self, "session_notes_edit"):
            self.session_notes_edit.setPlainText(condition)
        self.session.notes = condition
        path = self._condition_context_path()
        number = condition_number_from_path(path)
        if path is None or path.suffix.lower() != ".vna" or not number:
            self.statusBar().showMessage("工况已应用到当前 VNA notes")
            return
        try:
            self._write_condition_readme_from_panel(path, number, condition)
        except OSError as exc:
            self.statusBar().showMessage(f"工况保存失败：{exc}")
            QtWidgets.QMessageBox.warning(self, "工况保存失败", str(exc))
            return
        self._refresh_condition_panel()
        self.statusBar().showMessage(f"工况已写入 {path.parent / 'readme.txt'}")

    def _write_condition_readme_from_panel(self, path: Path, number: str, condition: str) -> None:
        if hasattr(self, "condition_readme_preview"):
            preview_text = self.condition_readme_preview.toPlainText()
            preview_condition = condition_for_number(preview_text, number)
            prefer_preview = self._condition_preview_dirty and not self._condition_edit_dirty
            if preview_condition is not None and (preview_condition == condition or prefer_preview):
                write_condition_readme_text(path.parent, preview_text)
                self.session.notes = preview_condition
                if hasattr(self, "session_notes_edit"):
                    self.session_notes_edit.setPlainText(preview_condition)
                if hasattr(self, "condition_edit"):
                    self._condition_loading = True
                    try:
                        self.condition_edit.setPlainText(preview_condition)
                    finally:
                        self._condition_loading = False
                self._condition_edit_dirty = False
                self._condition_preview_dirty = False
                return
            updated_preview = update_condition_readme_text(preview_text, number, condition)
            write_condition_readme_text(path.parent, updated_preview)
            self._condition_edit_dirty = False
            self._condition_preview_dirty = False
            return
        self._write_condition_readme_for_path(path, condition)

    def _write_condition_readme_for_path(self, path: Path, condition: str) -> None:
        number = condition_number_from_path(path)
        if path.suffix.lower() != ".vna" or not number:
            return
        write_condition_readme(path.parent, number, condition)

    def _condition_for_save_path(self, path: Path) -> str:
        number = condition_number_from_path(path)
        preview_condition = None
        if number and hasattr(self, "condition_readme_preview"):
            preview_condition = condition_for_number(
                self.condition_readme_preview.toPlainText(),
                number,
            )
        if self._condition_edit_dirty and hasattr(self, "condition_edit"):
            return self.condition_edit.toPlainText()
        condition_folder = self._condition_folder()
        same_folder = (
            condition_folder is not None
            and condition_folder.resolve() == path.parent.resolve()
        )
        if same_folder and self._condition_preview_dirty and preview_condition is not None:
            return preview_condition
        try:
            stored_condition = condition_for_number(read_condition_readme(path.parent), number)
        except OSError:
            stored_condition = None
        if stored_condition is not None:
            return stored_condition
        if same_folder and preview_condition is not None:
            return preview_condition
        return self.session_notes_edit.toPlainText()

    def _apply_condition_from_readme_for_path(self, path: Path) -> None:
        number = condition_number_from_path(path)
        if not number:
            self._refresh_condition_panel()
            return
        try:
            readme_text = read_condition_readme(path.parent)
        except OSError:
            self._refresh_condition_panel()
            return
        condition = condition_for_number(readme_text, number)
        if condition is not None:
            self.session.notes = condition
            if hasattr(self, "session_notes_edit"):
                self.session_notes_edit.setPlainText(condition)
        self._refresh_condition_panel()

    def _build_general_panel(self) -> QtWidgets.QGroupBox:
        panel = QtWidgets.QGroupBox("General")
        form = QtWidgets.QFormLayout(panel)
        form.setContentsMargins(8, 4, 8, 4)
        form.addRow("Layout", self.layout_mode_combo)
        form.addRow("Overlay", self.overlay_checkbox)
        return panel

    def _build_routing_panel(self) -> QtWidgets.QGroupBox:
        panel = QtWidgets.QGroupBox("Routing")
        form = QtWidgets.QFormLayout(panel)
        form.setContentsMargins(8, 4, 8, 4)
        form.addRow("Reference", self.reference_channel_combo)
        form.addRow("Responses", self.response_channel_list)
        return panel

    def _build_status_panel(self) -> QtWidgets.QGroupBox:
        panel = QtWidgets.QGroupBox("Status")
        form = QtWidgets.QFormLayout(panel)
        form.setContentsMargins(8, 4, 8, 4)
        form.addRow("Device", self.device_info_label)
        form.addRow("Run", self.run_info_label)
        return panel

    def _build_condition_panel(self) -> QtWidgets.QWidget:
        panel = QtWidgets.QWidget()
        panel.setObjectName("legacyLeftPanel")
        layout = QtWidgets.QVBoxLayout(panel)
        layout.setContentsMargins(6, 6, 6, 6)
        layout.setSpacing(6)

        header = QtWidgets.QLabel("工况记录")
        header.setObjectName("legacyGroupTitle")
        layout.addWidget(header)

        form = QtWidgets.QFormLayout()
        form.setContentsMargins(0, 0, 0, 0)
        form.setSpacing(4)
        self.condition_file_label = QtWidgets.QLabel("未保存")
        self.condition_file_label.setObjectName("legacyText")
        self.condition_number_label = QtWidgets.QLabel("--")
        self.condition_number_label.setObjectName("legacyText")
        form.addRow("当前文件", self.condition_file_label)
        form.addRow("当前编号", self.condition_number_label)
        layout.addLayout(form)

        edit_label = QtWidgets.QLabel("当前工况")
        edit_label.setObjectName("legacyMiniLabel")
        layout.addWidget(edit_label)
        self.condition_edit = QtWidgets.QPlainTextEdit()
        self.condition_edit.setPlaceholderText("例如：2号减振器主基板，开#3环境门")
        self.condition_edit.setFixedHeight(max(48, self.condition_edit.fontMetrics().lineSpacing() * 3 + 12))
        self.condition_edit.textChanged.connect(self._condition_text_changed)
        layout.addWidget(self.condition_edit)

        preview_label = QtWidgets.QLabel("readme.txt 编辑")
        preview_label.setObjectName("legacyMiniLabel")
        layout.addWidget(preview_label)
        self.condition_readme_preview = QtWidgets.QPlainTextEdit()
        self.condition_readme_preview.setPlaceholderText("可直接编辑所有编号工况，按 Ctrl+S 或点“应用”保存 readme.txt")
        self.condition_readme_preview.setMinimumHeight(180)
        self.condition_readme_preview.textChanged.connect(self._condition_preview_changed)
        layout.addWidget(self.condition_readme_preview, 1)

        buttons = QtWidgets.QHBoxLayout()
        buttons.setSpacing(6)
        self.condition_apply_button = QtWidgets.QPushButton("应用")
        self.condition_apply_button.setToolTip("保存当前工况和下方 readme.txt 编辑内容（Ctrl+S）")
        self.condition_refresh_button = QtWidgets.QPushButton("刷新 readme")
        self.condition_apply_button.clicked.connect(self._apply_condition_notes)
        self.condition_refresh_button.clicked.connect(self._refresh_condition_panel)
        buttons.addWidget(self.condition_apply_button)
        buttons.addWidget(self.condition_refresh_button)
        layout.addLayout(buttons)
        self.condition_save_shortcut = QtGui.QShortcut(QtGui.QKeySequence.StandardKey.Save, panel)
        self.condition_save_shortcut.setContext(QtCore.Qt.WidgetWithChildrenShortcut)
        self.condition_save_shortcut.activated.connect(self._apply_condition_notes)
        return panel

    def _build_display_panel(
        self,
        title: str,
        display_combo: QtWidgets.QComboBox,
        value_combo: QtWidgets.QComboBox,
        xscale_combo: QtWidgets.QComboBox,
        yscale_combo: QtWidgets.QComboBox,
        trace_combo: QtWidgets.QComboBox,
    ) -> QtWidgets.QGroupBox:
        panel = QtWidgets.QGroupBox(title)
        form = QtWidgets.QFormLayout(panel)
        form.setContentsMargins(8, 4, 8, 4)
        form.addRow("Mode", display_combo)
        form.addRow("Value", value_combo)
        form.addRow("X Scale", xscale_combo)
        form.addRow("Y Scale", yscale_combo)
        form.addRow("Trace", trace_combo)
        return panel

    def _build_marker_fields(self, prefix: str) -> dict[str, QtWidgets.QLabel]:
        fields: dict[str, QtWidgets.QLabel] = {}
        for key in ("trace", "x1", "y1", "x2", "y2", "dx", "dy"):
            fields[key] = QtWidgets.QLabel("--")
            fields[key].setMinimumWidth(70 if key == "trace" else 58)
        return fields

    def _build_marker_panel(
        self, title: str, fields: dict[str, QtWidgets.QLabel]
    ) -> QtWidgets.QGroupBox:
        panel = QtWidgets.QGroupBox(f"{title} Marker Readout")
        layout = QtWidgets.QVBoxLayout(panel)
        layout.setContentsMargins(8, 4, 8, 4)
        button_row = QtWidgets.QHBoxLayout()
        peak_button = QtWidgets.QToolButton()
        peak_button.setText("^")
        valley_button = QtWidgets.QToolButton()
        valley_button.setText("v")
        mark_button = QtWidgets.QToolButton()
        mark_button.setText("Mark")
        mark_button.setCheckable(True)
        data_tip_button = QtWidgets.QToolButton()
        data_tip_button.setText("Data Tip")
        data_tip_button.setCheckable(True)
        clear_button = QtWidgets.QToolButton()
        clear_button.setText("Clr")
        clear_tip_button = QtWidgets.QToolButton()
        clear_tip_button.setText("Clr Tip")
        button_row.addWidget(peak_button)
        button_row.addWidget(valley_button)
        button_row.addWidget(mark_button)
        button_row.addWidget(data_tip_button)
        button_row.addWidget(clear_button)
        button_row.addWidget(clear_tip_button)
        button_row.addStretch(1)
        layout.addLayout(button_row)

        form = QtWidgets.QFormLayout()
        form.addRow("Trace", fields["trace"])
        form.addRow("X1", fields["x1"])
        form.addRow("Y1", fields["y1"])
        form.addRow("X2", fields["x2"])
        form.addRow("Y2", fields["y2"])
        form.addRow("dX", fields["dx"])
        form.addRow("dY", fields["dy"])
        layout.addLayout(form)
        key = title.lower()
        peak_button.clicked.connect(lambda _checked=False, plot_key=key: self._find_trace_extremum(plot_key, "peak"))
        valley_button.clicked.connect(lambda _checked=False, plot_key=key: self._find_trace_extremum(plot_key, "valley"))
        mark_button.clicked.connect(lambda _checked=False, plot_key=key: self._toggle_mark_at_cursor(plot_key))
        data_tip_button.clicked.connect(self._toggle_data_tips)
        clear_button.clicked.connect(lambda _checked=False, plot_key=key: self._clear_marker_pair(plot_key))
        clear_tip_button.clicked.connect(lambda _checked=False, plot_key=key: self._clear_data_tips(plot_key))
        if key == "top":
            self.top_mark_button = mark_button
            self.top_data_tip_button = data_tip_button
        else:
            self.bottom_mark_button = mark_button
            self.bottom_data_tip_button = data_tip_button
        return panel

    def _build_session_tab(self):
        widget = QtWidgets.QWidget()
        self.session_widget = widget
        form = QtWidgets.QFormLayout(widget)
        self.session_title_edit = QtWidgets.QLineEdit()
        self.session_notes_edit = QtWidgets.QPlainTextEdit()
        self.session_notes_edit.setMinimumHeight(140)
        form.addRow("Title", self.session_title_edit)
        form.addRow("Notes", self.session_notes_edit)
        return widget

    def _build_legacy_left_panel(self) -> QtWidgets.QWidget:
        self._channels_backend_widget = self._build_channels_tab()
        self._channels_backend_widget.setParent(self)
        self._channels_backend_widget.hide()
        self._acquisition_backend_widget = self._build_acquisition_tab()
        self._acquisition_backend_widget.setParent(self)
        self._acquisition_backend_widget.hide()
        panel = QtWidgets.QWidget()
        panel.setObjectName("legacyLeftPanel")
        panel.setStyleSheet(self._legacy_left_panel_stylesheet())
        layout = QtWidgets.QGridLayout(panel)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)
        layout.addWidget(self._build_legacy_channel_panel(), 0, 0)
        layout.addWidget(self._build_legacy_frequency_panel(), 0, 1)
        layout.addWidget(self._build_legacy_processing_panel(), 1, 0)
        layout.addWidget(self._build_legacy_trigger_panel(), 1, 1)
        layout.setRowStretch(0, 1)
        layout.setRowStretch(1, 1)
        layout.setColumnStretch(0, 1)
        layout.setColumnStretch(1, 1)
        return panel

    def _legacy_left_panel_stylesheet(self, theme: dict[str, object] | None = None) -> str:
        theme = theme or self._theme()
        return self._theme_stylesheet(
            """
            QWidget#legacyLeftPanel {
                background: @window_bg@;
            }
            QFrame#legacyPanel {
                background: @panel_bg@;
                border: 1px solid @border@;
                border-radius: 10px;
            }
            QLabel#legacyPanelTitle {
                background: transparent;
                color: @accent@;
                font-weight: 700;
                font-size: 9pt;
                padding: 4px 6px 4px 8px;
                border-left: 3px solid @accent@;
                border-radius: 0;
            }
            QLabel#legacyGroupTitle {
                background: transparent;
                color: @accent@;
                font-weight: 700;
                font-size: 9pt;
                padding: 2px 0;
            }
            QLabel#legacyMiniLabel {
                background: transparent;
                color: @muted_text@;
                font-weight: normal;
                font-size: 8pt;
                padding: 0;
            }
            QLabel#legacyText {
                background: @cell_bg@;
                color: @label_text@;
                font-weight: 600;
                font-size: 8pt;
                padding: 4px;
                border-radius: 4px;
            }
            QLabel#legacyCell {
                background: @panel_bg_alt@;
                color: @text@;
                font-weight: 600;
                font-size: 8pt;
                padding: 4px;
                border: 1px solid @control_border@;
                border-radius: 4px;
            }
            QLabel#legacyGrayCell {
                background: @cell_bg@;
                color: @label_text@;
                font-weight: 600;
                font-size: 8pt;
                padding: 4px;
                border-radius: 4px;
            }
            QComboBox, QLineEdit, QSpinBox, QDoubleSpinBox {
                background: @control_bg@;
                color: @text@;
                font-weight: normal;
                font-size: 8pt;
                min-height: 22px;
                border: 1px solid @control_border@;
                border-radius: 4px;
                padding: 1px 16px 1px 5px;
                selection-background-color: @accent@;
                selection-color: @on_accent@;
            }
            QComboBox:focus, QLineEdit:focus, QSpinBox:focus, QDoubleSpinBox:focus {
                border: 1px solid @accent@;
            }
            QSpinBox#legacyNoArrowSpinBox, QDoubleSpinBox#legacyNoArrowSpinBox {
                padding: 1px 5px;
            }
            QSpinBox::up-button, QDoubleSpinBox::up-button {
                subcontrol-origin: border;
                subcontrol-position: top right;
                width: 16px;
                height: 12px;
                border-left: 1px solid @border@;
                border-bottom: 1px solid @border@;
                background: @cell_bg@;
                border-top-right-radius: 4px;
            }
            QSpinBox::down-button, QDoubleSpinBox::down-button {
                subcontrol-origin: border;
                subcontrol-position: bottom right;
                width: 16px;
                height: 12px;
                border-left: 1px solid @border@;
                background: @cell_bg@;
                border-bottom-right-radius: 4px;
            }
            QSpinBox::up-arrow, QDoubleSpinBox::up-arrow {
                image: none;
                width: 0;
                height: 0;
                border-left: 4px solid transparent;
                border-right: 4px solid transparent;
                border-bottom: 6px solid @label_text@;
            }
            QSpinBox::down-arrow, QDoubleSpinBox::down-arrow {
                image: none;
                width: 0;
                height: 0;
                border-left: 4px solid transparent;
                border-right: 4px solid transparent;
                border-top: 6px solid @label_text@;
            }
            QPushButton {
                background: @control_bg@;
                color: @text@;
                font-weight: 600;
                font-size: 8pt;
                min-height: 22px;
                border: 1px solid @control_border@;
                border-radius: 4px;
                padding: 1px 5px;
            }
            QPushButton:hover {
                background: @cell_bg@;
                border-color: @accent@;
                color: @accent@;
            }
            QPushButton:pressed {
                background: @border@;
            }
            QPushButton[role="primary"] {
                background: @accent@;
                color: @on_accent@;
                border-color: @accent@;
            }
            QPushButton[role="primary"]:hover {
                background: @accent_hover@;
                border-color: @accent_hover@;
                color: @on_accent@;
            }
            QPushButton:disabled {
                background: @disabled_bg@;
                color: @disabled_text@;
                border-color: @border@;
            }
            QCheckBox {
                background: @cell_bg@;
                color: @text@;
                font-weight: normal;
                font-size: 8pt;
                min-height: 22px;
                padding: 1px 5px;
                border: 1px solid @control_border@;
                border-radius: 4px;
            }
            QCheckBox::indicator {
                width: 13px;
                height: 13px;
            }
            QCheckBox::indicator:unchecked {
                background: @table_bg@;
                border: 1px solid @control_border@;
                border-radius: 3px;
            }
            QCheckBox::indicator:checked {
                background: @accent_alt@;
                border: 1px solid @axis@;
                border-radius: 3px;
            }
            QSlider::groove:horizontal {
                background: @panel_bg_alt@;
                height: 20px;
                border: 1px solid @control_border@;
                border-radius: 10px;
            }
            QSlider::handle:horizontal {
                background: @accent_alt@;
                width: 12px;
                margin: -2px 0px;
                border: 1px solid @label_text@;
                border-radius: 6px;
            }
        """,
            theme,
        )

    @staticmethod
    def _legacy_panel(title: str) -> tuple[QtWidgets.QFrame, QtWidgets.QVBoxLayout]:
        panel = QtWidgets.QFrame()
        panel.setObjectName("legacyPanel")
        layout = QtWidgets.QVBoxLayout(panel)
        layout.setContentsMargins(8, 4, 8, 6)
        layout.setSpacing(8)
        title_label = QtWidgets.QLabel(title)
        title_label.setObjectName("legacyPanelTitle")
        title_label.setAlignment(QtCore.Qt.AlignCenter)
        layout.addWidget(title_label)
        return panel, layout

    @staticmethod
    def _legacy_label(text: str, object_name: str = "legacyCell") -> QtWidgets.QLabel:
        label = QtWidgets.QLabel(text)
        label.setObjectName(object_name)
        label.setAlignment(QtCore.Qt.AlignCenter)
        return label

    def _build_legacy_channel_panel(self) -> QtWidgets.QWidget:
        panel, layout = self._legacy_panel("通道设置")
        top_row = QtWidgets.QHBoxLayout()
        top_row.addWidget(self.channel_select_combo, 1)
        top_row.addWidget(self.channel_enabled_checkbox, 1)
        top_row.addWidget(self._legacy_label("", "legacyCell"), 0)
        layout.addLayout(top_row)

        range_row = QtWidgets.QHBoxLayout()
        range_row.addWidget(self.channel_full_scale_combo, 1)
        range_row.addWidget(self.channel_coupling_combo, 1)
        layout.addLayout(range_row)
        layout.addStretch(1)

        layout.addWidget(self._legacy_label("通道标签", "legacyGrayCell"))
        layout.addWidget(self.channel_label_edit)

        eu_row = QtWidgets.QHBoxLayout()
        eu_row.setSpacing(4)
        self.channel_sensitivity_edit.setFixedWidth(48)
        self.channel_sensitivity_edit.setAlignment(QtCore.Qt.AlignCenter)
        self.channel_sensitivity_edit.setObjectName("legacyNoArrowSpinBox")
        self.channel_sensitivity_edit.setButtonSymbols(QtWidgets.QAbstractSpinBox.NoButtons)
        self.channel_unit_edit.setMinimumWidth(76)
        self.channel_unit_edit.setSizePolicy(QtWidgets.QSizePolicy.Expanding, QtWidgets.QSizePolicy.Fixed)
        unit_suffix = self._legacy_label("/V", "legacyGrayCell")
        unit_suffix.setFixedWidth(24)
        eu_row.addWidget(self.channel_sensitivity_edit, 0)
        eu_row.addWidget(self.channel_unit_edit, 1)
        eu_row.addWidget(unit_suffix, 0)
        layout.addLayout(eu_row)

        db_row = QtWidgets.QHBoxLayout()
        db_row.addStretch(1)
        db_row.addWidget(self.channel_db_ref_edit, 1)
        db_row.addWidget(self._legacy_label("0dB", "legacyGrayCell"), 0)
        layout.addLayout(db_row)
        return panel

    def _build_legacy_frequency_panel(self) -> QtWidgets.QWidget:
        panel, layout = self._legacy_panel("频率范围")
        self.bandwidth_combo = QtWidgets.QComboBox()
        self.bandwidth_combo.addItems(list(self.BANDWIDTH_OPTIONS_HZ))
        self.bandwidth_combo.setCurrentText("BW=1.0KHz")
        self.bandwidth_combo.currentTextChanged.connect(self._bandwidth_changed)
        self._make_compact_combo(self.bandwidth_combo, 9)
        self.aa_filters_button = QtWidgets.QPushButton("抗混叠滤波")
        self.aa_filters_button.setEnabled(False)
        self.aa_filters_button.setToolTip(
            "AA Filters On. NI USB-4431 anti-alias filtering is hardware-managed by DAQmx; "
            "this legacy indicator is shown for reference and is not a user toggle."
        )
        layout.addWidget(self.bandwidth_combo)
        layout.addWidget(self.aa_filters_button)
        layout.addWidget(self._legacy_label("记录长度", "legacyGrayCell"))
        length_row = QtWidgets.QHBoxLayout()
        length_row.setSpacing(4)
        length_min_label = self._legacy_label("2048", "legacyText")
        length_min_label.setFixedWidth(40)
        length_max_label = self._legacy_label("8192", "legacyText")
        length_max_label.setFixedWidth(40)
        self.frame_size_edit.setFixedWidth(66)
        self.frame_size_edit.setAlignment(QtCore.Qt.AlignCenter)
        self.frame_size_edit.setObjectName("legacyNoArrowSpinBox")
        self.frame_size_edit.setButtonSymbols(QtWidgets.QAbstractSpinBox.NoButtons)
        length_row.addWidget(length_min_label)
        length_row.addWidget(self.frame_size_edit, 1)
        length_row.addWidget(length_max_label)
        layout.addLayout(length_row)
        self.frame_size_slider = QtWidgets.QSlider(QtCore.Qt.Horizontal)
        self.frame_size_slider.setRange(2048, 8192)
        self.frame_size_slider.setSingleStep(2048)
        self.frame_size_slider.setPageStep(2048)
        self.frame_size_slider.setValue(4096)
        self.frame_size_slider.valueChanged.connect(self._frame_size_slider_changed)
        self.frame_size_edit.valueChanged.connect(self._frame_size_edit_changed)
        layout.addWidget(self.frame_size_slider)
        layout.addStretch(1)
        self.df_label = self._legacy_label("dF=0.625 Hz", "legacyGrayCell")
        layout.addWidget(self.df_label)
        return panel

    def _build_legacy_processing_panel(self) -> QtWidgets.QWidget:
        panel, layout = self._legacy_panel("处理")
        layout.addWidget(self.average_mode_combo)
        layout.addWidget(self._legacy_label("平均次数", "legacyGrayCell"))
        count_row = QtWidgets.QHBoxLayout()
        count_row.addWidget(self._legacy_label("1", "legacyText"))
        count_row.addWidget(self.average_count_edit, 1)
        count_row.addWidget(self._legacy_label("1000", "legacyText"))
        layout.addLayout(count_row)
        self.average_count_slider = QtWidgets.QSlider(QtCore.Qt.Horizontal)
        self.average_count_slider.setRange(1, 1000)
        self.average_count_slider.setValue(20)
        self.average_count_slider.valueChanged.connect(self.average_count_edit.setValue)
        self.average_count_edit.valueChanged.connect(self.average_count_slider.setValue)
        layout.addWidget(self.average_count_slider)
        self.reject_combo = QtWidgets.QComboBox()
        for label, value in self.REJECT_MODE_ITEMS:
            self.reject_combo.addItem(label, value)
        self.reject_combo.setToolTip(
            "剔除模式：不剔除 / 过载剔除 / 双击剔除 / 全部剔除"
        )
        self._make_compact_combo(self.reject_combo, 9)
        self.reject_combo.currentTextChanged.connect(self._reject_mode_changed)
        self.overlap_combo = QtWidgets.QComboBox()
        for label, value in self.OVERLAP_MODE_ITEMS:
            self.overlap_combo.addItem(label, value)
        self.overlap_combo.setCurrentIndex(0)
        self._make_compact_combo(self.overlap_combo, 9)
        self.overlap_combo.setToolTip(
            "重叠处理：无重叠 / 50%重叠 / 最大重叠；只影响瞬时/平均处理帧，连续记录仍保存原始时域数据。"
        )
        self.window_combo = QtWidgets.QComboBox()
        self.window_combo.addItems(list(self.PROCESSING_WINDOW_LABELS.values()))
        self.window_combo.setToolTip("处理窗函数")
        self._make_compact_combo(self.window_combo, 9)
        self.window_combo.currentTextChanged.connect(self._processing_window_changed)
        layout.addWidget(self.reject_combo)
        layout.addWidget(self.overlap_combo)
        layout.addWidget(self.window_combo)
        return panel

    def _build_legacy_trigger_panel(self) -> QtWidgets.QWidget:
        panel, layout = self._legacy_panel("触发")
        layout.addWidget(self.trigger_mode_combo)

        source_row = QtWidgets.QHBoxLayout()
        source_row.addWidget(self.trigger_source_combo, 1)
        source_row.addWidget(self.trigger_level_percent_combo, 1)
        layout.addLayout(source_row)
        abs_row = QtWidgets.QHBoxLayout()
        abs_row.addWidget(self._legacy_label("Abs Level (V)", "legacyText"))
        abs_row.addWidget(self.trigger_level_edit, 1)
        layout.addLayout(abs_row)

        abs_label = self._legacy_label("绝对阈值", "legacyText")
        abs_label.setAlignment(QtCore.Qt.AlignCenter)
        abs_label.setToolTip("输入绝对幅值超过所选阈值时触发。")
        layout.addWidget(abs_label)

        layout.addWidget(self._legacy_label("延迟", "legacyGrayCell"))
        delay_row = QtWidgets.QHBoxLayout()
        delay_row.addWidget(self._legacy_label("-100", "legacyText"))
        delay_row.addWidget(self.pretrigger_samples_edit, 1)
        delay_row.addWidget(self._legacy_label("100", "legacyText"))
        layout.addLayout(delay_row)
        layout.addWidget(self.trigger_delay_slider)
        layout.addWidget(self.trigger_enable)
        return panel

    def _build_channels_tab(self):
        widget = QtWidgets.QWidget()
        layout = QtWidgets.QVBoxLayout(widget)
        layout.setContentsMargins(6, 6, 6, 6)
        layout.setSpacing(6)

        self.channel_list = QtWidgets.QListWidget()
        self.channel_list.hide()
        self.channel_list.currentRowChanged.connect(self._load_channel_editor_from_row)

        matrix_group = QtWidgets.QGroupBox("MC Setup")
        matrix_group.hide()
        matrix_layout = QtWidgets.QVBoxLayout(matrix_group)
        matrix_layout.setContentsMargins(6, 6, 6, 6)
        self.channel_grid = QtWidgets.QTableWidget(0, 9)
        self.channel_grid.setHorizontalHeaderLabels(
            ["On", "Chan", "Full Scale", "Coupling", "Offset", "Label", "EU/Volt", "Per EU", "0 dB Ref"]
        )
        self.channel_grid.setSelectionBehavior(QtWidgets.QAbstractItemView.SelectRows)
        self.channel_grid.setSelectionMode(QtWidgets.QAbstractItemView.SingleSelection)
        self.channel_grid.setEditTriggers(
            QtWidgets.QAbstractItemView.DoubleClicked
            | QtWidgets.QAbstractItemView.EditKeyPressed
            | QtWidgets.QAbstractItemView.SelectedClicked
        )
        self.channel_grid.setAlternatingRowColors(True)
        self.channel_grid.verticalHeader().setVisible(False)
        self.channel_grid.setMinimumHeight(210)
        self.channel_grid.setItemDelegateForColumn(
            0, ComboBoxDelegate(["On", "Off"], self.channel_grid)
        )
        self.channel_grid.setItemDelegateForColumn(
            2,
            ComboBoxDelegate(
                self._channel_full_scale_options,
                self.channel_grid,
            ),
        )
        self.channel_grid.setItemDelegateForColumn(
            3, ComboBoxDelegate(self._channel_coupling_options, self.channel_grid)
        )
        self.channel_grid.setItemDelegateForColumn(
            7, ComboBoxDelegate(self.CHANNEL_PER_EU_OPTIONS, self.channel_grid)
        )
        self.channel_grid.currentCellChanged.connect(self._channel_grid_row_changed)
        self.channel_grid.itemChanged.connect(self._channel_grid_item_changed)
        grid_header = self.channel_grid.horizontalHeader()
        grid_header.setSectionResizeMode(QtWidgets.QHeaderView.Interactive)
        grid_header.setMinimumSectionSize(64)
        self.channel_grid.setColumnWidth(0, 62)
        self.channel_grid.setColumnWidth(1, 62)
        self.channel_grid.setColumnWidth(2, 96)
        self.channel_grid.setColumnWidth(3, 84)
        self.channel_grid.setColumnWidth(4, 72)
        self.channel_grid.setColumnWidth(5, 96)
        self.channel_grid.setColumnWidth(6, 82)
        self.channel_grid.setColumnWidth(7, 76)
        self.channel_grid.setColumnWidth(8, 76)
        matrix_layout.addWidget(self.channel_grid)
        self.channel_grid_group = matrix_group

        editor_panel = QtWidgets.QWidget()
        self.channel_enabled_checkbox = QtWidgets.QCheckBox("启用")
        self.channel_select_combo = QtWidgets.QComboBox()
        self.channel_select_combo.setEditable(False)
        self.channel_name_edit = QtWidgets.QLineEdit()
        self.channel_name_edit.setReadOnly(True)
        self.channel_name_edit.hide()
        self.channel_physical_edit = QtWidgets.QLineEdit()
        self.channel_label_edit = QtWidgets.QLineEdit()
        self.channel_reference_checkbox = QtWidgets.QCheckBox("Reference")
        self.channel_iepe_checkbox = QtWidgets.QCheckBox("IEPE")
        self.channel_iepe_current_edit = CompactDoubleSpinBox()
        self.channel_iepe_current_edit.setRange(0.0, 20.0)
        self.channel_iepe_current_edit.setDecimals(3)
        self.channel_coupling_combo = QtWidgets.QComboBox()
        self.channel_coupling_combo.addItems(self.CHANNEL_COUPLING_OPTIONS)
        self.channel_sensitivity_edit = CompactDoubleSpinBox()
        self.channel_sensitivity_edit.setRange(0.0, 1_000_000.0)
        self.channel_sensitivity_edit.setDecimals(6)
        self.channel_unit_edit = QtWidgets.QLineEdit()
        self.channel_offset_edit = QtWidgets.QDoubleSpinBox()
        self.channel_offset_edit.setRange(-8.0, 8.0)
        self.channel_offset_edit.setDecimals(6)
        self.channel_per_eu_combo = QtWidgets.QComboBox()
        self.channel_per_eu_combo.addItems(self.CHANNEL_PER_EU_OPTIONS)
        self.channel_db_ref_edit = CompactDoubleSpinBox()
        self.channel_db_ref_edit.setRange(-1_000_000.0, 1_000_000.0)
        self.channel_db_ref_edit.setDecimals(6)
        self.channel_full_scale_combo = QtWidgets.QComboBox()
        for value in self.CHANNEL_FULL_SCALE_OPTIONS:
            self.channel_full_scale_combo.addItem(self._format_full_scale_option(value), value)
        self.channel_full_scale_combo.addItem("Auto", -1.0)

        self.channel_table = QtWidgets.QTableWidget(0, 15)
        self.channel_table.setHorizontalHeaderLabels(
            [
                "Enabled",
                "Name",
                "Physical",
                "Reference",
                "IEPE",
                "IEPE mA",
                "Coupling",
                "Sensitivity",
                "Unit",
                "Full Scale",
                "Label",
                "Offset",
                "Per EU",
                "0 dB Ref",
                "Reserved",
            ]
        )
        header = self.channel_table.horizontalHeader()
        header.setSectionResizeMode(QtWidgets.QHeaderView.Interactive)
        header.setMinimumSectionSize(72)
        self.channel_table.setHorizontalScrollMode(QtWidgets.QAbstractItemView.ScrollPerPixel)
        self.channel_table.setHorizontalScrollBarPolicy(QtCore.Qt.ScrollBarAsNeeded)
        self.channel_table.setSizeAdjustPolicy(
            QtWidgets.QAbstractScrollArea.AdjustToContentsOnFirstShow
        )
        self.channel_table.setWordWrap(False)
        self.channel_table.hide()

        editor_layout = QtWidgets.QVBoxLayout(editor_panel)
        editor_layout.setContentsMargins(0, 0, 0, 0)
        editor_layout.setSpacing(6)

        button_row = QtWidgets.QHBoxLayout()
        self.channel_apply_button = QtWidgets.QPushButton("Apply")
        self.channel_mc_setup_button = QtWidgets.QPushButton("MC Setup...")
        self.channel_set_all_checkbox = QtWidgets.QCheckBox("Set All")
        self.channel_auto_range_button = QtWidgets.QPushButton("Auto Range")
        self.channel_copy_first_button = QtWidgets.QPushButton("Copy Ch1")
        button_row.addWidget(self.channel_apply_button)
        button_row.addWidget(self.channel_mc_setup_button)
        button_row.addWidget(self.channel_set_all_checkbox)
        button_row.addWidget(self.channel_auto_range_button)
        button_row.addWidget(self.channel_copy_first_button)
        button_row.addStretch(1)
        editor_layout.addLayout(button_row)

        basic_group = QtWidgets.QGroupBox("CHANNEL SETUP")
        basic_form = QtWidgets.QFormLayout(basic_group)
        basic_form.setContentsMargins(8, 6, 8, 6)
        basic_form.addRow(self.channel_enabled_checkbox)
        basic_form.addRow("Channel", self.channel_select_combo)
        basic_form.addRow("Label", self.channel_label_edit)
        basic_form.addRow(self.channel_reference_checkbox)
        basic_form.addRow("Coupling", self.channel_coupling_combo)
        basic_form.addRow("Full Scale", self.channel_full_scale_combo)
        basic_form.addRow("Offset", self.channel_offset_edit)
        editor_layout.addWidget(basic_group)

        advanced_group = QtWidgets.QGroupBox("Advanced NI Device Defaults")
        advanced_group.setCheckable(True)
        advanced_group.setChecked(True)
        advanced_group.setMinimumHeight(260)
        advanced_group.setSizePolicy(
            QtWidgets.QSizePolicy.Expanding,
            QtWidgets.QSizePolicy.MinimumExpanding,
        )
        advanced_layout = QtWidgets.QVBoxLayout(advanced_group)
        advanced_layout.setContentsMargins(8, 8, 8, 8)
        advanced_layout.setSpacing(8)
        hardware_form = QtWidgets.QFormLayout()
        hardware_form.addRow("Physical", self.channel_physical_edit)
        advanced_layout.addLayout(hardware_form)

        sensor_group = QtWidgets.QGroupBox("Sensor / IEPE")
        sensor_form = QtWidgets.QFormLayout(sensor_group)
        sensor_form.setContentsMargins(8, 6, 8, 6)
        sensor_form.addRow(self.channel_iepe_checkbox)
        sensor_form.addRow("IEPE mA", self.channel_iepe_current_edit)
        advanced_layout.addWidget(sensor_group)

        eu_group = QtWidgets.QGroupBox("Engineering Units")
        eu_form = QtWidgets.QFormLayout(eu_group)
        eu_form.setContentsMargins(8, 6, 8, 6)
        eu_form.addRow("EU/Volt", self.channel_sensitivity_edit)
        eu_form.addRow("EU Label", self.channel_unit_edit)
        eu_form.addRow("Per EU", self.channel_per_eu_combo)
        eu_form.addRow("0 dB Ref", self.channel_db_ref_edit)
        advanced_layout.addWidget(eu_group)
        editor_layout.addWidget(advanced_group, 1)
        layout.addWidget(editor_panel, 2)

        self.channel_enabled_checkbox.toggled.connect(self._apply_channel_editor_to_row)
        self.channel_reference_checkbox.toggled.connect(self._apply_channel_editor_to_row)
        self.channel_iepe_checkbox.toggled.connect(self._apply_channel_editor_to_row)
        self.channel_iepe_current_edit.valueChanged.connect(self._apply_channel_editor_to_row)
        self.channel_coupling_combo.currentTextChanged.connect(self._apply_channel_editor_to_row)
        self.channel_offset_edit.valueChanged.connect(self._apply_channel_editor_to_row)
        self.channel_sensitivity_edit.valueChanged.connect(self._apply_channel_editor_to_row)
        self.channel_per_eu_combo.currentTextChanged.connect(self._apply_channel_editor_to_row)
        self.channel_db_ref_edit.valueChanged.connect(self._apply_channel_editor_to_row)
        self.channel_full_scale_combo.currentTextChanged.connect(self._apply_channel_editor_to_row)
        self.channel_select_combo.currentIndexChanged.connect(self._channel_select_combo_changed)
        self.channel_physical_edit.editingFinished.connect(self._apply_channel_editor_to_row)
        self.channel_label_edit.editingFinished.connect(self._apply_channel_editor_to_row)
        self.channel_unit_edit.editingFinished.connect(self._apply_channel_editor_to_row)
        self.channel_apply_button.clicked.connect(self._apply_channel_editor_to_row)
        self.channel_mc_setup_button.clicked.connect(self._open_mc_setup_dialog)
        self.channel_auto_range_button.clicked.connect(self._channel_auto_range_current)
        self.channel_copy_first_button.clicked.connect(self._channel_copy_from_first)
        return widget

    @staticmethod
    def _format_full_scale_option(value: float) -> str:
        if value >= 1.0:
            return f"{value:.3g} V"
        millivolts = value * 1000.0
        if millivolts >= 1.0:
            return f"{millivolts:.3g} mV"
        return f"{value:.6g} V"

    @staticmethod
    def _parse_full_scale_text(text: str, default: float) -> float:
        stripped = str(text).strip().lower()
        if stripped == "auto":
            return -1.0
        for value in MainWindow.CHANNEL_FULL_SCALE_OPTIONS:
            if stripped == MainWindow._format_full_scale_option(value).lower():
                return value
        multiplier = 1.0
        if stripped.endswith("mv"):
            multiplier = 1e-3
            stripped = stripped[:-2]
        elif stripped.endswith("uv"):
            multiplier = 1e-6
            stripped = stripped[:-2]
        elif stripped.endswith("kv"):
            multiplier = 1e3
            stripped = stripped[:-2]
        elif stripped.endswith("v"):
            stripped = stripped[:-1]
        try:
            return float(stripped.strip()) * multiplier
        except ValueError:
            return default

    def _full_scale_from_combo(self) -> float:
        match_index = self.channel_full_scale_combo.findText(
            self.channel_full_scale_combo.currentText(),
            QtCore.Qt.MatchFixedString,
        )
        if match_index >= 0:
            data = self.channel_full_scale_combo.itemData(match_index)
            if data is not None:
                return float(data)
        return self._parse_full_scale_text(self.channel_full_scale_combo.currentText(), 10.0)

    def _rebuild_channel_list(self) -> None:
        if not hasattr(self, "channel_list"):
            return
        current_row = self.channel_list.currentRow()
        self.channel_list.blockSignals(True)
        self.channel_list.clear()
        if hasattr(self, "channel_select_combo"):
            self.channel_select_combo.blockSignals(True)
            self.channel_select_combo.clear()
        for row in range(self.channel_table.rowCount()):
            name = self.channel_table.item(row, 1).text()
            label_item = self.channel_table.item(row, 10) if self.channel_table.columnCount() > 10 else None
            label_text = label_item.text().strip() if label_item is not None else ""
            enabled = self.channel_table.item(row, 0).checkState() == QtCore.Qt.Checked
            display_name = f"{name}  {label_text}".strip() if label_text else name
            item_text = display_name if enabled else f"{display_name} (off)"
            self.channel_list.addItem(item_text)
            if hasattr(self, "channel_select_combo"):
                self.channel_select_combo.addItem(item_text, row)
        self.channel_list.blockSignals(False)
        if self.channel_list.count():
            target_row = current_row if 0 <= current_row < self.channel_list.count() else 0
            self.channel_list.setCurrentRow(target_row)
            if hasattr(self, "channel_select_combo"):
                self.channel_select_combo.setCurrentIndex(target_row)
        else:
            self._load_channel_editor_from_row(-1)
        if hasattr(self, "channel_select_combo"):
            self.channel_select_combo.blockSignals(False)
        self._sync_channel_grid()

    def _sync_channel_select_combo(self, row: int) -> None:
        if not hasattr(self, "channel_select_combo"):
            return
        self.channel_select_combo.blockSignals(True)
        if 0 <= row < self.channel_select_combo.count():
            self.channel_select_combo.setCurrentIndex(row)
        else:
            self.channel_select_combo.setCurrentIndex(-1)
        self.channel_select_combo.blockSignals(False)

    def _channel_select_combo_changed(self, index: int) -> None:
        if self._channel_editor_loading or not hasattr(self, "channel_list"):
            return
        row = self.channel_select_combo.itemData(index)
        if row is None:
            row = index
        row = int(row)
        if 0 <= row < self.channel_list.count() and self.channel_list.currentRow() != row:
            self.channel_list.setCurrentRow(row)

    def _first_channel_locked(self) -> bool:
        return self.controller.backend.__class__.__name__ not in {"NetDaqBackend", "ReplayBackend"}

    def _channel_offset_writable(self) -> bool:
        return self.controller.backend.__class__.__name__ != "NetDaqBackend"

    def _channel_hardware_settings_writable(self, row: int) -> bool:
        backend = self.controller.backend
        if backend.__class__.__name__ != "NetDaqBackend":
            return True
        return bool(
            backend.profile is not None and 0 <= row < len(backend.profile.channels)
            and backend.profile.channels[row]["channel_type"] in {0, 6, 8}
            and backend.settings.transport != "usb")

    def _channel_range_is_nominal(self, row: int) -> bool:
        backend = self.controller.backend
        return bool(
            backend.__class__.__name__ == "NetDaqBackend"
            and backend.profile is not None and 0 <= row < len(backend.profile.channels)
            and backend.profile.qualification == "dasp_parameters"
            and self._channel_software_full_scale_limit(row) is None)

    def _channel_software_full_scale_limit(self, row: int) -> float | None:
        backend = self.controller.backend
        if (backend.__class__.__name__ == "NetDaqBackend" and backend.profile is not None
                and 0 <= row < len(backend.profile.channels)):
            return backend.profile.software_full_scale_limit(row)
        return None

    def _channel_full_scale_writable(self, row: int) -> bool:
        if self._channel_software_full_scale_limit(row) is not None:
            return True
        return self._channel_hardware_settings_writable(row)

    def _channel_full_scale_options(self, row: int) -> list[str]:
        limit = self._channel_software_full_scale_limit(row)
        return [self._format_full_scale_option(value) for value in self.CHANNEL_FULL_SCALE_OPTIONS
                if limit is None or value <= limit] + ["Auto"]

    def _normalize_channel_full_scale(self, row: int, value: float) -> float:
        limit = self._channel_software_full_scale_limit(row)
        if limit is not None and (not np.isfinite(value) or not (value == -1 or 0 < value <= limit)):
            return limit
        return value

    def _channel_full_scale_tooltip(self, row: int) -> str:
        if self._channel_software_full_scale_limit(row) is not None:
            return ("硬件输入固定为 ±10 V；此处设置显示范围、百分比触发阈值及软件过载剔除阈值。\n"
                    "不会改变 ADC 增益、电压换算或原始记录。Auto 使用 ±10 V 作为阈值基准。\n"
                    "采集中修改仅调整显示，本轮触发和剔除判据保持不变；停止后用于下次采集。\n"
                    "图窗自动范围不会改动此设置。")
        return ""

    def _channel_usb_mode_control(self, row: int) -> bool:
        backend = self.controller.backend
        return bool(
            backend.__class__.__name__ == "NetDaqBackend" and backend.profile is not None
            and 0 <= row < len(backend.profile.channels)
            and backend.profile.has_usb_coupling_control(row))

    def _channel_coupling_writable(self, row: int) -> bool:
        if self._channel_usb_mode_control(row):
            return self._acquisition_thread is None and self._recording_thread is None
        return self._channel_hardware_settings_writable(row)

    def _sync_usb_mode_editability(self) -> None:
        if any(self._channel_usb_mode_control(row) for row in range(self.channel_table.rowCount())):
            self._load_channel_editor_from_row(self.channel_list.currentRow())
            self._sync_channel_grid()
        self._sync_backend_config_controls()
        self._sync_save_controls()

    def _can_save_session(self) -> bool:
        return self._acquisition_thread is None and self._recording_thread is None

    def _sync_save_controls(self) -> None:
        idle = self._can_save_session()
        for name in ("save_session_button", "save_session_action", "save_default_action"):
            control = getattr(self, name, None)
            if control is not None:
                control.setEnabled(idle)
        for dialog in self.findChildren(MCSetupDialog):
            dialog.save_as_button.setEnabled(idle)

    def _channel_coupling_options(self, row: int) -> list[str]:
        return ["DC", "IEPE"] if self._channel_usb_mode_control(row) else self.CHANNEL_COUPLING_OPTIONS

    def _parse_channel_coupling(self, row: int, text: str) -> str:
        raw = text.strip().lower()
        return ("bias" if raw == "iepe" else raw) if self._channel_usb_mode_control(row) else raw or "ac"

    def _channel_coupling_label(self, row: int, *, compact: bool = False) -> str:
        if self._channel_usb_mode_control(row):
            return "IEPE" if self.channel_table.item(row, 6).text() == "bias" else "DC"
        if self._channel_range_is_nominal(row):
            return "设备" if compact else "设备当前模式"
        backend = self.controller.backend
        if (backend.__class__.__name__ == "NetDaqBackend" and backend.profile is not None
                and 0 <= row < len(backend.profile.channels)
                and not self._channel_hardware_settings_writable(row)
                and backend.profile.channels[row]["input_mode"] == "iepe"):
            return "IEPE" if compact else "IEPE（固定）"
        return self.channel_table.item(row, 6).text()

    def _restore_channel_hardware_labels(self) -> None:
        coupling = self.channel_coupling_combo
        scale = self.channel_full_scale_combo
        coupling_block = QtCore.QSignalBlocker(coupling)
        scale_block = QtCore.QSignalBlocker(scale)
        for index in range(coupling.count()):
            if coupling.model().item(index) is not None:
                coupling.model().item(index).setEnabled(True)
            raw = coupling.itemData(index)
            if isinstance(raw, str) and raw in self.CHANNEL_COUPLING_OPTIONS:
                coupling.setItemText(index, raw)
        for index in range(scale.count()):
            value = scale.itemData(index)
            if isinstance(value, (int, float)) and value > 0:
                scale.setItemText(index, self._format_full_scale_option(float(value)))
        del coupling_block, scale_block

    def _sync_channel_grid(self) -> None:
        if not hasattr(self, "channel_grid"):
            return
        current_row = self.channel_list.currentRow()
        self._channel_editor_loading = True
        self.channel_grid.blockSignals(True)
        self.channel_grid.setRowCount(self.channel_table.rowCount())
        for row in range(self.channel_table.rowCount()):
            enabled = self.channel_table.item(row, 0).checkState() == QtCore.Qt.Checked
            name = self.channel_table.item(row, 1).text()
            physical = self.channel_table.item(row, 2).text()
            label = self.channel_table.item(row, 10).text()
            coupling = self.channel_table.item(row, 6).text()
            full_scale = self.channel_table.item(row, 9).text()
            offset = self.channel_table.item(row, 11).text()
            sensitivity = self.channel_table.item(row, 7).text()
            per_eu = self.channel_table.item(row, 12).text()
            db_ref = self.channel_table.item(row, 13).text()
            row_values = [
                "On" if enabled else "Off",
                name,
                "Auto" if full_scale.startswith("-") else full_scale,
                self._channel_coupling_label(row),
                offset,
                label,
                sensitivity,
                per_eu,
                db_ref,
            ]
            for col, value in enumerate(row_values):
                item = self.channel_grid.item(row, col)
                if item is None:
                    item = QtWidgets.QTableWidgetItem()
                    self.channel_grid.setItem(row, col, item)
                item.setText(value)
                if col == 1:
                    item.setFlags(item.flags() & ~QtCore.Qt.ItemIsEditable)
                    item.setToolTip(physical)
                elif col == 4 and not self._channel_offset_writable():
                    item.setFlags(item.flags() & ~QtCore.Qt.ItemIsEditable)
                    item.setToolTip("该后端不支持偏移设置；自动去直流使用独立的软件高通。")
                elif col in (2, 3) and not (
                        self._channel_coupling_writable(row) if col == 3
                        else self._channel_full_scale_writable(row)):
                    item.setFlags(item.flags() & ~QtCore.Qt.ItemIsEditable)
                    item.setToolTip(FIXED_CHANNEL_OPTIONS_TOOLTIP)
                else:
                    item.setFlags(item.flags() | QtCore.Qt.ItemIsEditable)
                    item.setToolTip(self._channel_full_scale_tooltip(row) if col == 2 else "")
        if 0 <= current_row < self.channel_grid.rowCount():
            self.channel_grid.selectRow(current_row)
            self.channel_grid.setCurrentCell(current_row, 0)
        self.channel_grid.blockSignals(False)
        self._channel_editor_loading = False

    def _channel_grid_row_changed(self, current_row: int, _current_column: int, _prev_row: int, _prev_column: int) -> None:
        if hasattr(self, "channel_list") and self.channel_list.currentRow() != current_row:
            self.channel_list.setCurrentRow(current_row)

    def _channel_grid_item_changed(self, item: QtWidgets.QTableWidgetItem) -> None:
        if self._channel_editor_loading:
            return
        row = item.row()
        col = item.column()
        if row < 0 or row >= self.channel_table.rowCount():
            return
        if col == 4 and not self._channel_offset_writable():
            self._sync_channel_grid()
            return
        if col in (2, 3) and not (
                self._channel_coupling_writable(row) if col == 3
                else self._channel_full_scale_writable(row)):
            self._sync_channel_grid()
            return
        text = item.text().strip()
        old_aliases = self._channel_aliases_for_table_row(row)
        old_full_scale = self._channel_table_full_scale(row)
        if col == 0:
            self.channel_table.item(row, 0).setCheckState(
                QtCore.Qt.Checked if text.lower() in {"on", "1", "true", "yes"} else QtCore.Qt.Unchecked
            )
        elif col == 2:
            self.channel_table.item(row, 9).setText(
                f"{self._normalize_channel_full_scale(row, self._parse_full_scale_text(text, 10.0)):.6g}"
            )
        elif col == 3:
            self.channel_table.item(row, 6).setText(self._parse_channel_coupling(row, text))
            self._apply_bias_defaults_to_table_row(row)
        elif col == 4:
            self.channel_table.item(row, 11).setText(f"{self._parse_float(text, 0.0):.6g}")
        elif col == 5:
            self.channel_table.item(row, 10).setText(text)
        elif col == 6:
            self.channel_table.item(row, 7).setText(f"{self._parse_float(text, 1.0):.6g}")
        elif col == 7:
            self.channel_table.item(row, 12).setText(text or "/Volt")
        elif col == 8:
            self.channel_table.item(row, 13).setText(f"{self._parse_float(text, 1.0):.6g}")
        else:
            return
        self._rebuild_channel_list()
        self.channel_list.setCurrentRow(row)
        self._reload_channel_selectors(include_new_responses=(col == 0))
        if (col == 2 and row == self._trigger_channel_index()
                and self._channel_software_full_scale_limit(row) is not None):
            self._trigger_level_percent_changed(self.trigger_level_percent_combo.currentText())
        self._read_session_from_widgets()
        if col == 2:
            new_aliases = self._channel_aliases_for_table_row(row)
            new_full_scale = self._channel_table_full_scale(row)
            if not np.isclose(old_full_scale, new_full_scale, rtol=1e-12, atol=1e-12):
                self._refresh_full_scale_axis_ranges_for_channels(
                    list(old_aliases | new_aliases),
                    force_auto_y=True,
                )

    def _apply_bias_defaults_to_table_row(self, row: int) -> None:
        if self.controller.backend.__class__.__name__ == "NetDaqBackend":
            self._sync_netdaq_channel_mode(row)
            return
        coupling = self.channel_table.item(row, 6).text().strip().lower()
        if coupling != "bias":
            self.channel_table.item(row, 4).setCheckState(QtCore.Qt.Unchecked)
            return
        self.channel_table.item(row, 4).setCheckState(QtCore.Qt.Checked)
        self.channel_table.item(row, 5).setText(f"{self.DEFAULT_IEPE_CURRENT_MA:.6g}")
        if self._parse_float(self.channel_table.item(row, 7).text(), 0.0) <= 1.0:
            self.channel_table.item(row, 7).setText(f"{self.DEFAULT_EU_PER_VOLT:.6g}")
        if not self.channel_table.item(row, 8).text().strip():
            self.channel_table.item(row, 8).setText(self.DEFAULT_ENGINEERING_UNIT)

    @staticmethod
    def _parse_float(text: str, default: float) -> float:
        try:
            return float(text)
        except ValueError:
            return default

    def _load_channel_editor_from_row(self, row: int) -> None:
        self._channel_editor_loading = True
        widgets = (
            self.channel_select_combo,
            self.channel_enabled_checkbox,
            self.channel_name_edit,
            self.channel_physical_edit,
            self.channel_label_edit,
            self.channel_reference_checkbox,
            self.channel_iepe_checkbox,
            self.channel_iepe_current_edit,
            self.channel_coupling_combo,
            self.channel_offset_edit,
            self.channel_sensitivity_edit,
            self.channel_unit_edit,
            self.channel_per_eu_combo,
            self.channel_db_ref_edit,
            self.channel_full_scale_combo,
        )
        valid = 0 <= row < self.channel_table.rowCount()
        for widget in widgets:
            widget.setEnabled(valid)
        if not valid:
            self.channel_enabled_checkbox.setChecked(False)
            self.channel_name_edit.setText("")
            self.channel_physical_edit.setText("")
            self.channel_label_edit.setText("")
            self.channel_reference_checkbox.setChecked(False)
            self.channel_iepe_checkbox.setChecked(False)
            self.channel_iepe_current_edit.setValue(0.0)
            self.channel_coupling_combo.setCurrentText("ac")
            self.channel_offset_edit.setValue(0.0)
            self.channel_sensitivity_edit.setValue(0.0)
            self.channel_unit_edit.setText("")
            self.channel_per_eu_combo.setCurrentText("/Volt")
            self.channel_db_ref_edit.setValue(1.0)
            self.channel_full_scale_combo.setCurrentText(self._format_full_scale_option(10.0))
            self._sync_channel_select_combo(-1)
            if hasattr(self, "channel_grid"):
                self.channel_grid.clearSelection()
            self._channel_editor_loading = False
            return
        self._sync_channel_select_combo(row)
        if hasattr(self, "channel_grid") and self.channel_grid.currentRow() != row:
            self.channel_grid.blockSignals(True)
            self.channel_grid.selectRow(row)
            self.channel_grid.setCurrentCell(row, 0)
            self.channel_grid.blockSignals(False)
        self.channel_enabled_checkbox.setChecked(
            self.channel_table.item(row, 0).checkState() == QtCore.Qt.Checked
        )
        self.channel_name_edit.setText(self.channel_table.item(row, 1).text())
        self.channel_physical_edit.setText(self.channel_table.item(row, 2).text())
        label_item = self.channel_table.item(row, 10) if self.channel_table.columnCount() > 10 else None
        self.channel_label_edit.setText(label_item.text() if label_item is not None else "")
        self.channel_reference_checkbox.setChecked(
            self.channel_table.item(row, 3).checkState() == QtCore.Qt.Checked
        )
        self.channel_iepe_checkbox.setChecked(
            self.channel_table.item(row, 4).checkState() == QtCore.Qt.Checked
        )
        self.channel_iepe_current_edit.setValue(float(self.channel_table.item(row, 5).text()))
        self.channel_coupling_combo.setCurrentText(self.channel_table.item(row, 6).text())
        self.channel_offset_edit.setValue(float(self.channel_table.item(row, 11).text()))
        self.channel_sensitivity_edit.setValue(float(self.channel_table.item(row, 7).text()))
        self.channel_unit_edit.setText(self.channel_table.item(row, 8).text())
        self.channel_per_eu_combo.setCurrentText(self.channel_table.item(row, 12).text())
        self.channel_db_ref_edit.setValue(float(self.channel_table.item(row, 13).text()))
        full_scale_value = float(self.channel_table.item(row, 9).text())
        if full_scale_value < 0.0:
            self.channel_full_scale_combo.setCurrentText("Auto")
        else:
            option_text = self._format_full_scale_option(full_scale_value)
            self.channel_full_scale_combo.setCurrentText(option_text)
        self._channel_editor_loading = False
        self._sync_netdaq_channel_mode(row)
        self._sync_backend_config_controls()

    def _sync_netdaq_channel_mode(self, row: int) -> None:
        backend = self.controller.backend
        if backend.__class__.__name__ != "NetDaqBackend":
            return
        self.channel_iepe_checkbox.setEnabled(False)
        self.channel_iepe_current_edit.setEnabled(False)
        self.__dict__.setdefault("_netdaq_editor_tooltips", {
            name: getattr(self, name).toolTip() for name in (
                "channel_offset_edit", "channel_physical_edit", "channel_reference_checkbox")})
        self.channel_offset_edit.setEnabled(False)
        self.channel_offset_edit.setToolTip("该后端不支持偏移设置；自动去直流使用独立的软件高通。")
        self.channel_physical_edit.setEnabled(False)
        self.channel_physical_edit.setToolTip("物理通道由设备配置和通道编号确定。")
        self.channel_reference_checkbox.setEnabled(False)
        self.channel_reference_checkbox.setToolTip("请在通道设置弹窗中选择传函参考通道。")
        if backend.profile is None or not 0 <= row < len(backend.profile.channels):
            if row == self.channel_list.currentRow():
                self.channel_coupling_combo.setEnabled(False)
                self.channel_full_scale_combo.setEnabled(False)
                self.channel_iepe_checkbox.setToolTip("NetDAQ IEPE 属于设备上报的通道模式，不能通过耦合索引设置")
                self.channel_iepe_checkbox.setText("IEPE（未确认）")
                previous = self._channel_editor_loading
                self._channel_editor_loading = True
                try:
                    self.channel_iepe_current_edit.setSpecialValueText("未确认")
                    self.channel_iepe_current_edit.setValue(0)
                finally:
                    self._channel_editor_loading = previous
            return
        entry = backend.profile.channels[row]
        selectable = self._channel_usb_mode_control(row)
        selected_coupling = self.channel_table.item(row, 6).text()
        if selectable and selected_coupling not in {"dc", "bias"}:
            # Older VNA files represented IEPE as AC + a separate flag. Plain
            # voltage/AC must not silently turn on excitation when imported.
            selected_coupling = (
                "bias" if self.channel_table.item(row, 4).checkState() == QtCore.Qt.Checked else "dc")
            self.channel_table.item(row, 6).setText(selected_coupling)
        iepe = backend.profile.iepe_settings(row, selected_coupling)
        enabled = bool(iepe["enabled"])
        mode_known = iepe.get("mode_known", True)
        current = iepe["current_ma"] or 0.0
        previous = self._channel_editor_loading
        self._channel_editor_loading = True
        try:
            self.channel_table.item(row, 4).setCheckState(QtCore.Qt.Checked if enabled else QtCore.Qt.Unchecked)
            self.channel_table.item(row, 5).setText(f"{current:g}")
            if row == self.channel_list.currentRow():
                self._restore_channel_hardware_labels()
                self.channel_iepe_checkbox.setText("IEPE" if mode_known else "IEPE（设备模式未确认）")
                self.channel_iepe_checkbox.setChecked(enabled)
                self.channel_iepe_current_edit.setSpecialValueText(
                    "未确认" if not mode_known or enabled and not iepe["current_known"] else "")
                self.channel_iepe_current_edit.setValue(current)
                supply_text = {"device_fixed": "设备固定供电", "external": "外部适调器供电",
                               "unspecified": "供电来源未记录", "none": "未启用"}[iepe["supply"]]
                self.channel_iepe_current_edit.setToolTip(
                    f"{supply_text}；" + ("电流来自已核实配置" if iepe["current_known"] else "电流数值未确认")
                    + "；仅显示，不下发电流设置")
                self.channel_iepe_checkbox.setToolTip(
                    f"已核实配置：{entry['input_mode']} / {supply_text}；硬件类型码 {entry['channel_type']}；"
                    "模式及电流只读，勾选状态不会开启恒流源")
                if (not mode_known or selectable) and not hasattr(self, "_dasp_original_range_tooltips"):
                    self._dasp_original_range_tooltips = (
                        self.channel_coupling_combo.toolTip(), self.channel_full_scale_combo.toolTip())
                if not mode_known:
                    self.channel_iepe_checkbox.setToolTip(
                        "DASP 参数兼容：IEPE 实际状态及电流未知，保留设备当前状态，不发送供电或模式命令。")
                    self.channel_coupling_combo.setToolTip(
                        "设备当前模式：硬件耦合和 IEPE 状态未确认，保留设备现状。"
                        "内部 dc 仅表示软件保留原始直流，不设置硬件耦合。")
                    self.channel_full_scale_combo.setToolTip(
                        "* 表示 DASP 声明的标称 ADC 电压范围；"
                        "不代表已确认硬件增益或完成独立校准。")
                elif not selectable and hasattr(self, "_dasp_original_range_tooltips"):
                    self.channel_coupling_combo.setToolTip(self._dasp_original_range_tooltips[0])
                    self.channel_full_scale_combo.setToolTip(self._dasp_original_range_tooltips[1])
                    del self._dasp_original_range_tooltips
                self.channel_coupling_combo.setEnabled(self._channel_coupling_writable(row))
                self.channel_full_scale_combo.setEnabled(self._channel_full_scale_writable(row))
            if entry["channel_type"] not in {0, 6, 8} or backend.settings.transport == "usb":
                option = (next(o for o in entry["options"] if o["coupling"] == selected_coupling)
                          if selectable else entry["options"][0])
                self.channel_table.item(row, 6).setText(option["coupling"])
                software_range = self._channel_software_full_scale_limit(row) is not None
                full_scale = (
                    self._normalize_channel_full_scale(row, self._channel_table_full_scale(row))
                    if software_range else float(option["full_scale_v"]))
                self.channel_table.item(row, 9).setText(f"{full_scale:g}")
                if row == self.channel_list.currentRow():
                    coupling = self.channel_coupling_combo
                    coupling_block = QtCore.QSignalBlocker(coupling)
                    coupling_index = coupling.findData(option["coupling"])
                    if coupling_index < 0:
                        coupling_index = coupling.findText(option["coupling"])
                    if coupling_index >= 0:
                        coupling.setItemData(coupling_index, option["coupling"])
                        coupling.setItemText(coupling_index, self._channel_coupling_label(row, compact=True))
                        coupling.setCurrentIndex(coupling_index)
                    if selectable:
                        for i in range(coupling.count()):
                            raw = coupling.itemData(i) or coupling.itemText(i)
                            coupling.setItemData(i, raw)
                            if raw in {"dc", "bias"}:
                                coupling.setItemText(i, "DC" if raw == "dc" else "IEPE")
                            coupling.model().item(i).setEnabled(raw in {"dc", "bias"})
                        coupling.setToolTip(
                            "DC=00，IEPE=01。下次开始采集前由采集线程写入并回读；"
                            "不设置 IEPE 电流，不自动去直流，也不丢弃切档后的帧。")
                        self.channel_iepe_checkbox.setToolTip(
                            "状态跟随输入模式选择；IEPE 恒流源的电流数值尚未确认。")
                        self.channel_full_scale_combo.setToolTip(
                            self._channel_full_scale_tooltip(row))
                    del coupling_block
                    text = "Auto" if full_scale < 0 else self._format_full_scale_option(full_scale)
                    scale = self.channel_full_scale_combo
                    scale_block = QtCore.QSignalBlocker(scale)
                    scale_index = scale.findData(full_scale)
                    if scale_index < 0:
                        scale_index = scale.findText(text)
                    if scale_index < 0:
                        scale.addItem(text, full_scale)
                        scale_index = scale.count() - 1
                    scale.setItemData(scale_index, full_scale)
                    scale.setItemText(scale_index, text + (
                        "*" if self._channel_range_is_nominal(row) else ""))
                    scale.setCurrentIndex(scale_index)
                    del scale_block
        finally:
            self._channel_editor_loading = previous

    def _apply_channel_editor_to_row(self, *_args) -> None:
        if self._channel_editor_loading or not hasattr(self, "channel_list"):
            return
        row = self.channel_list.currentRow()
        if row < 0 or row >= self.channel_table.rowCount():
            return
        sender = self.sender()
        full_scale_only = sender is self.channel_full_scale_combo
        rows = (
            range(self.channel_table.rowCount())
            if self.channel_set_all_checkbox.isChecked()
            else [row]
        )
        target_rows = list(rows)
        if (full_scale_only and self._channel_software_full_scale_limit(row) is not None
                and not self._can_save_session()):
            aliases: set[str] = set()
            for target_row in target_rows:
                if self._channel_software_full_scale_limit(target_row) is None:
                    continue
                value = self._normalize_channel_full_scale(target_row, self._full_scale_from_combo())
                self.channel_table.item(target_row, 9).setText(f"{value:.12g}")
                self._pending_display_range_channels.add(self.channel_table.item(target_row, 1).text())
                aliases.update(self._channel_aliases_for_table_row(target_row))
            self._load_channel_editor_from_row(row)
            self._sync_channel_grid()
            self._refresh_full_scale_axis_ranges_for_channels(list(aliases), force_auto_y=True)
            return
        old_full_scales = {
            target_row: self._channel_table_full_scale(target_row)
            for target_row in target_rows
        }
        old_aliases = {
            target_row: self._channel_aliases_for_table_row(target_row)
            for target_row in target_rows
        }
        for target_row in target_rows:
            self._write_channel_editor_to_table_row(target_row, full_scale_only=full_scale_only)
        self._rebuild_channel_list()
        self.channel_list.setCurrentRow(row)
        self._reload_channel_selectors(include_new_responses=not full_scale_only)
        full_scale_changed_aliases: set[str] = set()
        trigger_full_scale_changed = False
        trigger_channel_index = self._trigger_channel_index()
        for target_row in target_rows:
            new_full_scale = self._channel_table_full_scale(target_row)
            if not np.isclose(old_full_scales[target_row], new_full_scale, rtol=1e-12, atol=1e-12):
                full_scale_changed_aliases.update(old_aliases[target_row])
                full_scale_changed_aliases.update(self._channel_aliases_for_table_row(target_row))
                if target_row == trigger_channel_index:
                    trigger_full_scale_changed = True
        if trigger_full_scale_changed:
            self._trigger_level_percent_changed(self.trigger_level_percent_combo.currentText())
        self._read_session_from_widgets()
        self._refresh_full_scale_axis_ranges_for_channels(
            list(full_scale_changed_aliases)
            if full_scale_changed_aliases
            else [self.channel_table.item(target_row, 1).text() for target_row in target_rows],
            force_auto_y=bool(full_scale_changed_aliases),
        )

    def _write_channel_editor_to_table_row(self, row: int, full_scale_only: bool = False) -> None:
        if full_scale_only:
            self.channel_table.item(row, 9).setText(f"{self._full_scale_from_combo():.6g}")
            return
        self.channel_table.item(row, 0).setCheckState(
            QtCore.Qt.Checked if self.channel_enabled_checkbox.isChecked() else QtCore.Qt.Unchecked
        )
        if not self.channel_set_all_checkbox.isChecked() or row == self.channel_list.currentRow():
            self.channel_table.item(row, 2).setText(self.channel_physical_edit.text().strip())
        self.channel_table.item(row, 3).setCheckState(
            QtCore.Qt.Checked if self.channel_reference_checkbox.isChecked() else QtCore.Qt.Unchecked
        )
        coupling = self._current_combo_value(self.channel_coupling_combo).strip().lower() or "ac"
        bias_selected = coupling == "bias"
        self.channel_table.item(row, 4).setCheckState(
            QtCore.Qt.Checked if (self.channel_iepe_checkbox.isChecked() or bias_selected) else QtCore.Qt.Unchecked
        )
        iepe_current = self.channel_iepe_current_edit.value() or self.DEFAULT_IEPE_CURRENT_MA
        self.channel_table.item(row, 5).setText(f"{iepe_current:.6g}")
        self.channel_table.item(row, 6).setText(coupling)
        self.channel_table.item(row, 7).setText(f"{self.channel_sensitivity_edit.value():.6g}")
        self.channel_table.item(row, 8).setText(self.channel_unit_edit.text().strip() or "V")
        self._apply_bias_defaults_to_table_row(row)
        self.channel_table.item(row, 9).setText(f"{self._full_scale_from_combo():.6g}")
        label_item = self.channel_table.item(row, 10)
        if label_item is not None and (
            not self.channel_set_all_checkbox.isChecked() or row == self.channel_list.currentRow()
        ):
            label_item.setText(self.channel_label_edit.text().strip())
        self.channel_table.item(row, 11).setText(f"{self.channel_offset_edit.value():.6g}")
        self.channel_table.item(row, 12).setText(self.channel_per_eu_combo.currentText().strip() or "/Volt")
        self.channel_table.item(row, 13).setText(f"{self.channel_db_ref_edit.value():.6g}")

    def _channel_auto_range_current(self) -> None:
        row = self.channel_list.currentRow()
        if row < 0:
            return
        self.channel_full_scale_combo.setCurrentText("Auto")
        self._apply_channel_editor_to_row()
        self.statusBar().showMessage(f"Channel {self.channel_name_edit.text()} full scale set to Auto")

    def _channel_copy_from_first(self) -> None:
        if self.channel_table.rowCount() == 0:
            return
        current_row = self.channel_list.currentRow()
        if current_row <= 0:
            return
        self._channel_editor_loading = True
        source_label = self.channel_table.item(0, 10).text() if self.channel_table.item(0, 10) else ""
        self.channel_enabled_checkbox.setChecked(
            self.channel_table.item(0, 0).checkState() == QtCore.Qt.Checked
        )
        self.channel_physical_edit.setText(self.channel_table.item(current_row, 2).text())
        self.channel_label_edit.setText(source_label)
        self.channel_reference_checkbox.setChecked(
            self.channel_table.item(0, 3).checkState() == QtCore.Qt.Checked
        )
        self.channel_iepe_checkbox.setChecked(
            self.channel_table.item(0, 4).checkState() == QtCore.Qt.Checked
        )
        self.channel_iepe_current_edit.setValue(float(self.channel_table.item(0, 5).text()))
        self.channel_coupling_combo.setCurrentText(self.channel_table.item(0, 6).text())
        self.channel_offset_edit.setValue(float(self.channel_table.item(0, 11).text()))
        self.channel_sensitivity_edit.setValue(float(self.channel_table.item(0, 7).text()))
        self.channel_unit_edit.setText(self.channel_table.item(0, 8).text())
        self.channel_per_eu_combo.setCurrentText(self.channel_table.item(0, 12).text())
        self.channel_db_ref_edit.setValue(float(self.channel_table.item(0, 13).text()))
        full_scale_value = float(self.channel_table.item(0, 9).text())
        self.channel_full_scale_combo.setCurrentText(
            "Auto" if full_scale_value < 0.0 else self._format_full_scale_option(full_scale_value)
        )
        self._channel_editor_loading = False
        self._apply_channel_editor_to_row()
        self.statusBar().showMessage(
            f"Copied channel settings from {self.channel_table.item(0, 1).text()} to {self.channel_name_edit.text()}"
        )

    def _trigger_mode_changed(self, mode: str) -> None:
        normalized = self._current_combo_value(self.trigger_mode_combo).strip().lower()
        if normalized == "off (free run)":
            self.trigger_enable.setChecked(False)
            self.trigger_source_edit.setText("immediate")
        elif self.trigger_source_edit.text().strip().lower() == "immediate":
            self.trigger_source_edit.setText("ai0")
        self._sync_host_trigger_source()
        if "manual" not in normalized:
            self.trigger_enable.setChecked(False)
        self._sync_trigger_arm_button()
        self._sync_backend_config_controls()

    def _toggle_trigger_arm(self) -> None:
        if "manual" not in self._current_combo_value(self.trigger_mode_combo).strip().lower():
            self.trigger_enable.setChecked(False)
        self._sync_trigger_arm_button()

    def _sync_trigger_arm_button(self) -> None:
        if not hasattr(self, "trigger_enable"):
            return
        manual_mode = "manual" in self._current_combo_value(self.trigger_mode_combo).strip().lower()
        self.trigger_enable.setEnabled(manual_mode)
        self.trigger_enable.setText("已预备" if self.trigger_enable.isChecked() else "预备")
        self.trigger_enable.setToolTip(
            "Manual trigger arm state. Manual Arm modes require this to be Armed before acquisition."
            if manual_mode
            else "Arm is only used by Manual Arm trigger modes."
        )
        self._sync_backend_config_controls()

    def _trigger_source_combo_changed(self, text: str) -> None:
        if text.startswith("Ch"):
            try:
                channel_index = int(text[2:]) - 1
            except ValueError:
                channel_index = 0
            self.trigger_source_edit.setText(f"ai{max(0, channel_index)}")
            self._trigger_level_percent_changed(self.trigger_level_percent_combo.currentText())

    def _trigger_level_percent_changed(self, text: str) -> None:
        percent = abs(self._parse_trigger_percent_text(text))
        channel_index = self._trigger_channel_index()
        full_scale = self._channel_full_scale_for_trigger(channel_index)
        self.trigger_level_edit.blockSignals(True)
        self.trigger_level_edit.setValue(full_scale * percent / 100.0)
        self.trigger_level_edit.blockSignals(False)

    def _trigger_level_abs_changed(self, value: float) -> None:
        self._set_trigger_percent_from_level(float(value))

    def _trigger_channel_index(self) -> int:
        text = self.trigger_source_combo.currentText()
        if text.startswith("Ch"):
            try:
                return max(0, int(text[2:]) - 1)
            except ValueError:
                return 0
        return 0

    def _channel_full_scale_for_trigger(self, channel_index: int) -> float:
        if 0 <= channel_index < self.channel_table.rowCount():
            full_scale = self._parse_float(self.channel_table.item(channel_index, 9).text(), 10.0)
            if full_scale > 0.0:
                return full_scale
        return 10.0

    @staticmethod
    def _parse_trigger_percent_text(text: str) -> float:
        try:
            return float(text.strip().replace("%", ""))
        except ValueError:
            return 0.0

    def _set_trigger_percent_from_level(self, level: float, *, exact: bool = False) -> None:
        full_scale = self._channel_full_scale_for_trigger(self._trigger_channel_index())
        percent = 0.0 if full_scale == 0.0 else abs(level) * 100.0 / full_scale
        index = min(
            range(len(self.TRIGGER_LEVEL_PERCENT_VALUES)),
            key=lambda i: abs(self.TRIGGER_LEVEL_PERCENT_VALUES[i] - percent),
        )
        self.trigger_level_percent_combo.blockSignals(True)
        while self.trigger_level_percent_combo.count() > len(self.TRIGGER_LEVEL_PERCENT_OPTIONS):
            self.trigger_level_percent_combo.removeItem(self.trigger_level_percent_combo.count() - 1)
        legacy_match = np.isclose(
            self.TRIGGER_LEVEL_PERCENT_VALUES[index], percent, atol=1e-6, rtol=0.0,
        )
        nominal_match = np.isclose(
            self._parse_trigger_percent_text(self.TRIGGER_LEVEL_PERCENT_OPTIONS[index]),
            percent, atol=1e-10, rtol=0.0,
        )
        if exact and not (legacy_match or nominal_match):
            label = f"{percent:.12g}%"
            exact_index = self.trigger_level_percent_combo.findText(label)
            if exact_index < 0:
                self.trigger_level_percent_combo.addItem(label)
                exact_index = self.trigger_level_percent_combo.count() - 1
            self.trigger_level_percent_combo.setCurrentIndex(exact_index)
        else:
            self.trigger_level_percent_combo.setCurrentIndex(index)
        self.trigger_level_percent_combo.blockSignals(False)

    def _frame_size_slider_changed(self, value: int) -> None:
        snapped = min((2048, 4096, 8192), key=lambda candidate: abs(candidate - value))
        if self.frame_size_slider.value() != snapped:
            self.frame_size_slider.blockSignals(True)
            self.frame_size_slider.setValue(snapped)
            self.frame_size_slider.blockSignals(False)
        self.frame_size_edit.setValue(snapped)
        self._update_frequency_readout()

    def _frame_size_edit_changed(self, value: int) -> None:
        if hasattr(self, "frame_size_slider"):
            slider_value = min(max(value, self.frame_size_slider.minimum()), self.frame_size_slider.maximum())
            if self.frame_size_slider.value() != slider_value:
                self.frame_size_slider.blockSignals(True)
                self.frame_size_slider.setValue(slider_value)
                self.frame_size_slider.blockSignals(False)
        self._update_frequency_readout()

    def _update_frequency_readout(self) -> None:
        if not hasattr(self, "df_label"):
            return
        frame_size = max(1, int(self.frame_size_edit.value()))
        sample_rate = float(self.sample_rate_edit.value())
        backend = self.controller.backend
        if backend.__class__.__name__ == "NetDaqBackend":
            try:
                timing = backend.preview_timing(sample_rate)
            except DaqBackendError as exc:
                self.df_label.setText("采样率不可用")
                self.df_label.setToolTip(str(exc))
                return
            actual = timing["actual_sample_rate"]
            self.df_label.setText(f"Fs={actual:.6g} Hz\ndF={actual / frame_size:.4g} Hz")
            self.df_label.setToolTip(
                f"请求 {sample_rate:g} Hz；分频值 {timing['divisor']}；实际 {actual:.9g} Hz。\n"
                f"每帧 {frame_size} 点，时长 {frame_size / actual:.6g} 秒。\n"
                "记录长度是主机读帧/FFT 长度，不是设备停止采集的样本数。")
            return
        self.df_label.setText(f"dF={sample_rate / frame_size:.4g} Hz")
        self.df_label.setToolTip("")

    def _bandwidth_changed(self, text: str) -> None:
        bandwidth = self.BANDWIDTH_OPTIONS_HZ.get(text)
        if bandwidth is None:
            return
        self.sample_rate_edit.setValue(2.56 * bandwidth)
        self._update_frequency_readout()

    def _processing_window_changed(self, text: str) -> None:
        normalized = self._processing_window_value(text)
        if normalized == "hanning":
            self.force_window_checkbox.setChecked(False)
            self.exp_window_checkbox.setChecked(False)
        self.statusBar().showMessage(f"处理窗函数已设为 {text}")

    def _reject_mode_changed(self, text: str) -> None:
        normalized = self._current_combo_value(self.reject_combo).strip().lower()
        both = "both" in normalized
        self.reject_overload_checkbox.setChecked(both or "overload" in normalized)
        self.reject_double_hit_checkbox.setChecked(both or "double" in normalized)
        if "overload" in normalized or "double" in normalized:
            self.statusBar().showMessage(f"剔除模式已设为 {text}")

    def _build_acquisition_tab(self):
        widget = QtWidgets.QWidget()
        layout = QtWidgets.QVBoxLayout(widget)
        layout.setContentsMargins(6, 6, 6, 6)
        layout.setSpacing(8)

        acquisition_group = QtWidgets.QGroupBox("采集")
        form = QtWidgets.QFormLayout(acquisition_group)
        form.setContentsMargins(8, 6, 8, 6)
        self.sample_rate_edit = QtWidgets.QDoubleSpinBox()
        self.sample_rate_edit.setDecimals(1)
        self.sample_rate_edit.setRange(1.0, 102400.0)
        self.sample_rate_edit.setValue(2560.0)
        self.sample_rate_edit.valueChanged.connect(lambda _value: self._update_frequency_readout())
        self.frame_size_edit = QtWidgets.QSpinBox()
        self.frame_size_edit.setRange(128, 65536)
        self.frame_size_edit.setSingleStep(128)
        self.frame_size_edit.setValue(4096)
        self.average_mode_combo = QtWidgets.QComboBox()
        for label, value in self.AVERAGE_MODE_ITEMS:
            self.average_mode_combo.addItem(label, value)
        self.average_mode_combo.setCurrentIndex(0)
        self._make_compact_combo(self.average_mode_combo, 9)
        self.average_mode_combo.setToolTip(
            "线性平均：算术平均，到平均次数后停止；"
            "指数平均：持续加权平均，直到点击停止；"
            "峰值保持：保留峰值，到平均次数后停止；"
            "不平均：不做平均。"
        )
        self.average_count_edit = QtWidgets.QSpinBox()
        self.average_count_edit.setRange(1, 1024)
        self.average_count_edit.setValue(20)
        self.average_count_edit.setToolTip(
            "平均采集使用的帧数；智能选锤开启时仅合格敲击计数。线性平均/峰值保持到目标次数后停止。"
        )
        average_help = QtWidgets.QLabel(
            "Avg：线性平均为算术平均，指数平均为持续加权平均，峰值保持为峰值保留，不平均则直接显示。"
            "平均次数只会停止线性平均/峰值保持。"
        )
        average_help.setWordWrap(True)
        self.trigger_enable = QtWidgets.QPushButton("预备")
        self.trigger_enable.setCheckable(True)
        self.trigger_enable.setEnabled(False)
        self.trigger_enable.clicked.connect(self._toggle_trigger_arm)
        self.trigger_mode_combo = QtWidgets.QComboBox()
        for value in self.TRIGGER_MODE_OPTIONS:
            self.trigger_mode_combo.addItem(self.TRIGGER_MODE_LABELS.get(value, value), value)
        self.trigger_mode_combo.setCurrentIndex(0)
        self._make_compact_combo(self.trigger_mode_combo, 10)
        self.trigger_mode_combo.currentTextChanged.connect(self._trigger_mode_changed)
        self.trigger_source_edit = QtWidgets.QLineEdit("ai0")
        self.trigger_source_edit.hide()
        self.trigger_source_combo = QtWidgets.QComboBox()
        self.trigger_source_combo.addItems(["Ch1", "Ch2", "Ch3", "Ch4"])
        self._make_compact_combo(self.trigger_source_combo, 4)
        self.trigger_source_combo.currentTextChanged.connect(self._trigger_source_combo_changed)
        self.trigger_level_edit = CompactDoubleSpinBox()
        self.trigger_level_edit.setRange(0.0, 10.0)
        self.trigger_level_edit.setDecimals(9)
        self.trigger_level_edit.setSingleStep(0.01)
        self.trigger_level_edit.setSuffix(" V")
        self.trigger_level_edit.setMinimumWidth(78)
        self.trigger_level_edit.setToolTip(
            "Absolute trigger threshold in volts. Plot auto range does not change this value."
        )
        self.trigger_level_edit.valueChanged.connect(self._trigger_level_abs_changed)
        self.trigger_level_percent_combo = QtWidgets.QComboBox()
        self.trigger_level_percent_combo.addItems(self.TRIGGER_LEVEL_PERCENT_OPTIONS)
        self.trigger_level_percent_combo.setToolTip(
            "此百分比以通道量程为基准；首锤自动触发使用峰值的35%，换算后此栏可能不是35%。"
        )
        self.trigger_level_percent_combo.setCurrentText("0%")
        self._make_compact_combo(self.trigger_level_percent_combo, 4)
        self.trigger_level_percent_combo.currentTextChanged.connect(
            self._trigger_level_percent_changed
        )
        self.trigger_slope_combo = QtWidgets.QComboBox()
        self.trigger_slope_combo.addItem("Abs", "either")
        self.trigger_slope_combo.hide()
        self.pretrigger_samples_edit = QtWidgets.QSpinBox()
        self.pretrigger_samples_edit.setRange(-65536, 65536)
        self.pretrigger_samples_edit.setValue(0)
        self.trigger_timeout_edit = QtWidgets.QDoubleSpinBox()
        self.trigger_timeout_edit.setRange(0.1, 60.0)
        self.trigger_timeout_edit.setDecimals(2)
        self.trigger_timeout_edit.setValue(5.0)
        self.trigger_delay_slider = QtWidgets.QSlider(QtCore.Qt.Horizontal)
        self.trigger_delay_slider.setRange(-100, 100)
        self.trigger_delay_slider.valueChanged.connect(self.pretrigger_samples_edit.setValue)
        self.pretrigger_samples_edit.valueChanged.connect(self.trigger_delay_slider.setValue)
        self.trigger_delay_slider.setValue(self.pretrigger_samples_edit.value())

        form.addRow("采样率 (Hz)", self.sample_rate_edit)
        form.addRow("帧长度", self.frame_size_edit)
        form.addRow("平均模式", self.average_mode_combo)
        form.addRow("平均次数", self.average_count_edit)
        form.addRow("", average_help)
        layout.addWidget(acquisition_group)
        layout.addStretch(1)
        return widget

    def _build_trigger_panel(self) -> QtWidgets.QGroupBox:
        panel = QtWidgets.QGroupBox("触发")
        panel.setObjectName("legacyTriggerPanel")
        panel.setStyleSheet(self._legacy_trigger_panel_stylesheet(self._theme()))
        layout = QtWidgets.QVBoxLayout(panel)
        layout.setContentsMargins(8, 12, 8, 6)
        layout.setSpacing(5)
        layout.addWidget(self.trigger_mode_combo)

        row = QtWidgets.QHBoxLayout()
        row.addWidget(self.trigger_source_combo, 1)
        row.addWidget(self.trigger_level_percent_combo, 1)
        layout.addLayout(row)

        abs_label = QtWidgets.QLabel("绝对阈值")
        abs_label.setAlignment(QtCore.Qt.AlignCenter)
        abs_label.setToolTip("Trigger fires when the absolute input amplitude exceeds the selected level.")
        layout.addWidget(abs_label)

        delay_label = QtWidgets.QLabel("延迟")
        delay_label.setAlignment(QtCore.Qt.AlignCenter)
        layout.addWidget(delay_label)
        delay_row = QtWidgets.QHBoxLayout()
        delay_row.addWidget(QtWidgets.QLabel("-100"))
        delay_row.addWidget(self.pretrigger_samples_edit)
        delay_row.addWidget(QtWidgets.QLabel("100"))
        layout.addLayout(delay_row)
        layout.addWidget(self.trigger_delay_slider)
        layout.addWidget(self.trigger_enable)
        return panel

    @staticmethod
    def _legacy_trigger_panel_stylesheet(theme: dict[str, object]) -> str:
        on_accent = theme.get("on_accent", "#ffffff")
        return (
            f"QGroupBox#legacyTriggerPanel {{ background: {theme['panel_bg']}; color: {theme['text']}; font-weight: 700; "
            f"border: 1px solid {theme['border']}; border-radius: 8px; margin-top: 16px; }} "
            f"QGroupBox#legacyTriggerPanel::title {{ subcontrol-origin: margin; left: 10px; padding: 2px 8px; "
            f"background: {theme['window_bg']}; color: {theme['accent']}; border-left: 3px solid {theme['accent']}; }} "
            f"QGroupBox#legacyTriggerPanel QLabel, QGroupBox#legacyTriggerPanel QCheckBox {{ color: {theme['text']}; font-weight: normal; }} "
            f"QComboBox, QLineEdit, QSpinBox, QDoubleSpinBox {{ background: {theme.get('control_bg', theme['panel_bg_alt'])}; color: {theme['text']}; min-height: 22px; "
            f"border: 1px solid {theme['control_border']}; border-radius: 4px; padding: 2px 18px 2px 6px; }} "
            f"QPushButton {{ background: {theme.get('control_bg', theme['panel_bg_alt'])}; color: {theme['text']}; font-weight: 600; padding: 6px 14px; "
            f"border: 1px solid {theme['control_border']}; border-radius: 4px; }} "
            f"QPushButton:hover {{ background: {theme['cell_bg']}; border-color: {theme['accent']}; color: {theme['accent']}; }} "
            f"QPushButton[role=\"primary\"] {{ background: {theme['accent']}; color: {on_accent}; border-color: {theme['accent']}; }} "
            f"QSlider::groove:horizontal {{ background: {theme['panel_bg_alt']}; height: 24px; border: 1px solid {theme['control_border']}; border-radius: 12px; }} "
            f"QSlider::handle:horizontal {{ background: {theme['accent_alt']}; width: 16px; margin: -2px 0px; border: 1px solid {theme['label_text']}; border-radius: 8px; }}"
        )

    def _mc_setup_dialog_stylesheet(self) -> str:
        theme = self._theme()
        on_accent = theme.get("on_accent", "#ffffff")
        return (
            f"QDialog {{ background: {theme['window_bg']}; color: {theme['text']}; }} "
            f"QHeaderView::section {{ background: {theme['cell_bg']}; color: {theme['label_text']}; font-size: 9pt; font-weight: 700; padding: 4px; border: 1px solid {theme['control_border']}; }} "
            f"QTableWidget {{ background: {theme['table_bg']}; color: {theme['text']}; gridline-color: {theme['border']}; font-size: 9pt; border: 1px solid {theme['border']}; border-radius: 6px; }} "
            f"QTableWidget::item {{ background: {theme['panel_bg']}; color: {theme['text']}; padding: 2px; border-radius: 3px; }} "
            f"QTableWidget::item:selected {{ background: {theme.get('selection_bg', theme['accent'])}; color: {theme.get('selection_text', on_accent)}; }} "
            f"QPushButton {{ min-width: 72px; padding: 5px 10px; font-size: 9pt; font-weight: 600; "
            f"background: {theme.get('control_bg', theme['panel_bg_alt'])}; color: {theme['text']}; border: 1px solid {theme['control_border']}; border-radius: 4px; }} "
            f"QPushButton:hover {{ background: {theme['cell_bg']}; border-color: {theme['accent']}; color: {theme['accent']}; }} "
            f"QPushButton[role=\"primary\"] {{ background: {theme['accent']}; color: {on_accent}; border-color: {theme['accent']}; }} "
            f"QPushButton[role=\"primary\"]:hover {{ background: {theme['accent_hover']}; border-color: {theme['accent_hover']}; color: {on_accent}; }} "
            f"QLabel, QCheckBox {{ color: {theme['text']}; font-size: 9pt; font-weight: normal; }} "
            f"QComboBox {{ background: {theme.get('control_bg', theme['panel_bg_alt'])}; color: {theme['text']}; font-size: 9pt; padding: 3px 22px 3px 6px; border: 1px solid {theme['control_border']}; border-radius: 4px; }}"
        )

    def _build_excitation_tab(self, compact: bool = False):
        widget = QtWidgets.QWidget()
        form = QtWidgets.QFormLayout(widget)
        form.setContentsMargins(8, 6, 8, 6)
        form.setSpacing(6 if compact else 8)
        self.exc_enable = QtWidgets.QCheckBox("Enable AO excitation")
        self.exc_mode_combo = QtWidgets.QComboBox()
        self.exc_mode_combo.addItems(["external", "tone", "chirp", "random"])
        self.ao_channel_edit = QtWidgets.QLineEdit("ao0")
        self.exc_amplitude_edit = QtWidgets.QDoubleSpinBox()
        self.exc_amplitude_edit.setRange(0.0, 10.0)
        self.exc_amplitude_edit.setValue(1.0)
        self.exc_offset_edit = QtWidgets.QDoubleSpinBox()
        self.exc_offset_edit.setRange(-10.0, 10.0)
        self.exc_tone_edit = QtWidgets.QDoubleSpinBox()
        self.exc_tone_edit.setRange(1.0, 50000.0)
        self.exc_tone_edit.setValue(100.0)
        self.exc_chirp_start_edit = QtWidgets.QDoubleSpinBox()
        self.exc_chirp_start_edit.setRange(0.1, 50000.0)
        self.exc_chirp_start_edit.setValue(10.0)
        self.exc_chirp_stop_edit = QtWidgets.QDoubleSpinBox()
        self.exc_chirp_stop_edit.setRange(1.0, 50000.0)
        self.exc_chirp_stop_edit.setValue(2000.0)

        form.addRow(self.exc_enable)
        if compact:
            row1 = QtWidgets.QHBoxLayout()
            for label, widget_item in (
                ("AO", self.ao_channel_edit),
                ("Mode", self.exc_mode_combo),
                ("Amp", self.exc_amplitude_edit),
                ("Offset", self.exc_offset_edit),
            ):
                row1.addWidget(QtWidgets.QLabel(label))
                row1.addWidget(widget_item)
            form.addRow(row1)
            row2 = QtWidgets.QHBoxLayout()
            for label, widget_item in (
                ("Tone", self.exc_tone_edit),
                ("Chirp Start", self.exc_chirp_start_edit),
                ("Chirp Stop", self.exc_chirp_stop_edit),
            ):
                row2.addWidget(QtWidgets.QLabel(label))
                row2.addWidget(widget_item)
            row2.addStretch(1)
            form.addRow(row2)
        else:
            form.addRow("AO Channel", self.ao_channel_edit)
            form.addRow("Mode", self.exc_mode_combo)
            form.addRow("Amplitude (V)", self.exc_amplitude_edit)
            form.addRow("Offset (V)", self.exc_offset_edit)
            form.addRow("Tone Frequency (Hz)", self.exc_tone_edit)
            form.addRow("Chirp Start (Hz)", self.exc_chirp_start_edit)
            form.addRow("Chirp Stop (Hz)", self.exc_chirp_stop_edit)
        return widget

    def _build_modal_tab(self, compact: bool = False):
        widget = QtWidgets.QWidget()
        form = QtWidgets.QFormLayout(widget)
        form.setContentsMargins(8, 6, 8, 6)
        form.setSpacing(6 if compact else 8)
        self.modal_enable_checkbox = QtWidgets.QCheckBox("Enable modal processing")
        self.force_window_checkbox = QtWidgets.QCheckBox("Force window on reference")
        self.force_window_fraction_edit = QtWidgets.QDoubleSpinBox()
        self.force_window_fraction_edit.setRange(0.01, 1.0)
        self.force_window_fraction_edit.setDecimals(3)
        self.force_window_fraction_edit.setValue(0.2)
        self.exp_window_checkbox = QtWidgets.QCheckBox("Exponential window on responses")
        self.exp_window_decay_edit = QtWidgets.QDoubleSpinBox()
        self.exp_window_decay_edit.setRange(0.001, 1.0)
        self.exp_window_decay_edit.setDecimals(3)
        self.exp_window_decay_edit.setValue(0.1)
        self.reject_double_hit_checkbox = QtWidgets.QCheckBox("Reject double hit")
        self.double_hit_threshold_edit = QtWidgets.QDoubleSpinBox()
        self.double_hit_threshold_edit.setRange(0.01, 1.0)
        self.double_hit_threshold_edit.setDecimals(3)
        self.double_hit_threshold_edit.setValue(0.5)
        self.double_hit_delay_edit = QtWidgets.QDoubleSpinBox()
        self.double_hit_delay_edit.setRange(0.2, 0.5)
        self.double_hit_delay_edit.setDecimals(3)
        self.double_hit_delay_edit.setValue(0.2)
        self.reject_overload_checkbox = QtWidgets.QCheckBox("Reject overload")

        form.addRow(self.modal_enable_checkbox)
        if compact:
            row1 = QtWidgets.QHBoxLayout()
            row1.addWidget(self.force_window_checkbox)
            row1.addWidget(QtWidgets.QLabel("Force %"))
            row1.addWidget(self.force_window_fraction_edit)
            row1.addWidget(self.exp_window_checkbox)
            row1.addWidget(QtWidgets.QLabel("Exp Decay"))
            row1.addWidget(self.exp_window_decay_edit)
            form.addRow(row1)
            row2 = QtWidgets.QHBoxLayout()
            row2.addWidget(self.reject_double_hit_checkbox)
            row2.addWidget(QtWidgets.QLabel("Amp %"))
            row2.addWidget(self.double_hit_threshold_edit)
            row2.addWidget(QtWidgets.QLabel("Delay %"))
            row2.addWidget(self.double_hit_delay_edit)
            row2.addWidget(self.reject_overload_checkbox)
            form.addRow(row2)
        else:
            form.addRow(self.force_window_checkbox)
            form.addRow("Force Window Fraction", self.force_window_fraction_edit)
            form.addRow(self.exp_window_checkbox)
            form.addRow("Exponential Decay Fraction", self.exp_window_decay_edit)
            form.addRow(self.reject_double_hit_checkbox)
            form.addRow("Double Hit Threshold", self.double_hit_threshold_edit)
            form.addRow("Double Hit Delay", self.double_hit_delay_edit)
            form.addRow(self.reject_overload_checkbox)
        return widget

    def _load_session_to_widgets(self) -> None:
        if self.controller.backend.__class__.__name__ == "NetDaqBackend":
            self.controller.backend.apply_dc_removal_defaults(self.session.ai_channels)
        self.session_title_edit.setText(self.session.title)
        self.session_notes_edit.setPlainText(self.session.notes)
        self.channel_table.setRowCount(len(self.session.ai_channels))
        for row, channel in enumerate(self.session.ai_channels):
            self._set_channel_row(row, channel)
        self._rebuild_channel_list()
        self.sample_rate_edit.setValue(self.session.acquisition.sample_rate)
        self.frame_size_edit.setValue(self.session.acquisition.frame_size)
        if hasattr(self, "bandwidth_combo"):
            bandwidth_label = min(
                self.BANDWIDTH_OPTIONS_HZ,
                key=lambda label: abs(self.BANDWIDTH_OPTIONS_HZ[label] - self.session.acquisition.bandwidth_hz),
            )
            if self.controller.backend.__class__.__name__ in {"NetDaqBackend", "ReplayBackend"}:
                with QtCore.QSignalBlocker(self.bandwidth_combo):
                    self.bandwidth_combo.setCurrentText(bandwidth_label)
            else:
                self.bandwidth_combo.setCurrentText(bandwidth_label)
        average_index = self.average_mode_combo.findData(
            self.session.acquisition.averaging.mode
        )
        if average_index >= 0:
            self.average_mode_combo.setCurrentIndex(average_index)
        self.average_count_edit.setValue(self.session.acquisition.averaging.count)
        if hasattr(self, "average_count_slider"):
            self.average_count_slider.setValue(min(max(self.session.acquisition.averaging.count, 1), 1000))
        if hasattr(self, "frame_size_slider"):
            self.frame_size_slider.setValue(min(max(self.session.acquisition.frame_size, 2048), 8192))
        self._update_frequency_readout()
        keep_existing_overlay = any(self._stored_overlays[key] for key in ("top", "bottom"))
        overlay_enabled = self.session.acquisition.overlay_enabled or (
            keep_existing_overlay and self.overlay_checkbox.isChecked()
        )
        self.overlay_checkbox.setChecked(overlay_enabled)
        self.excitation_enabled_action.setChecked(self.session.acquisition.excitation.enabled)
        self.overlay_action.setChecked(overlay_enabled)
        self.trigger_enable.setChecked(self.session.acquisition.trigger.enabled)
        trigger_source = self.session.acquisition.trigger.source
        if not self.session.acquisition.trigger.enabled and trigger_source == "immediate":
            trigger_source = self.session.acquisition.reference_channel or "ai0"
        trigger_mode = getattr(self.session.acquisition.trigger, "mode", "Off (Free Run)")
        if trigger_mode not in self.TRIGGER_MODE_OPTIONS:
            trigger_mode = "Every Frame" if self.session.acquisition.trigger.enabled else "Off (Free Run)"
        index = self.trigger_mode_combo.findData(trigger_mode)
        self.trigger_mode_combo.setCurrentIndex(index if index >= 0 else 0)
        self._sync_trigger_arm_button()
        self.trigger_source_edit.setText(trigger_source)
        if trigger_source.startswith("ai"):
            try:
                trigger_channel = int(trigger_source[2:]) + 1
            except ValueError:
                trigger_channel = 1
            self.trigger_source_combo.setCurrentText(f"Ch{min(max(trigger_channel, 1), 4)}")
        self.trigger_level_edit.setValue(abs(self.session.acquisition.trigger.level))
        stored_trigger_percent = getattr(self.session.acquisition.trigger, "level_percent", None)
        if stored_trigger_percent is None:
            self._set_trigger_percent_from_level(self.session.acquisition.trigger.level)
        else:
            self._set_trigger_percent_from_level(self.session.acquisition.trigger.level, exact=True)
        self.trigger_slope_combo.setCurrentIndex(0)
        self.pretrigger_samples_edit.setValue(self.session.acquisition.trigger.pretrigger_samples)
        self.trigger_timeout_edit.setValue(self.session.acquisition.trigger.timeout_seconds)
        self.exc_enable.setChecked(self.session.acquisition.excitation.enabled)
        self.exc_mode_combo.setCurrentText(self.session.acquisition.excitation.mode)
        self.ao_channel_edit.setText(self.session.ao_channel or "ao0")
        self.exc_amplitude_edit.setValue(self.session.acquisition.excitation.amplitude)
        self.exc_offset_edit.setValue(self.session.acquisition.excitation.offset)
        self.exc_tone_edit.setValue(self.session.acquisition.excitation.tone_hz)
        self.exc_chirp_start_edit.setValue(self.session.acquisition.excitation.chirp_start_hz)
        self.exc_chirp_stop_edit.setValue(self.session.acquisition.excitation.chirp_stop_hz)
        self.modal_enable_checkbox.setChecked(self.session.acquisition.modal.enabled)
        self.modal_enabled_action.setChecked(self.session.acquisition.modal.enabled)
        self.force_window_checkbox.setChecked(self.session.acquisition.modal.force_window_enabled)
        self.force_window_action.setChecked(self.session.acquisition.modal.force_window_enabled)
        self.force_window_fraction_edit.setValue(self.session.acquisition.modal.force_window_fraction)
        self.exp_window_checkbox.setChecked(
            self.session.acquisition.modal.exponential_window_enabled
        )
        self.exp_window_action.setChecked(
            self.session.acquisition.modal.exponential_window_enabled
        )
        self.exp_window_decay_edit.setValue(
            self.session.acquisition.modal.exponential_decay_fraction
        )
        self.reject_double_hit_checkbox.setChecked(
            self.session.acquisition.modal.reject_double_hit
        )
        self.reject_double_hit_action.setChecked(
            self.session.acquisition.modal.reject_double_hit
        )
        self.double_hit_threshold_edit.setValue(
            self.session.acquisition.modal.double_hit_threshold
        )
        self.double_hit_delay_edit.setValue(
            self.session.acquisition.modal.double_hit_delay_fraction
        )
        self.reject_overload_checkbox.setChecked(
            self.session.acquisition.modal.reject_overload
        )
        self.reject_overload_action.setChecked(
            self.session.acquisition.modal.reject_overload
        )
        if hasattr(self, "window_combo"):
            self.window_combo.setCurrentText(
                self._processing_window_label(self.session.acquisition.processing_window)
            )
        if hasattr(self, "overlap_combo"):
            overlap_value = int(self.session.acquisition.overlap_percent)
            index = self.overlap_combo.findData(overlap_value)
            if index >= 0:
                self.overlap_combo.setCurrentIndex(index)
        if hasattr(self, "reject_combo"):
            self.reject_combo.blockSignals(True)
            if (
                self.session.acquisition.modal.reject_double_hit
                and self.session.acquisition.modal.reject_overload
            ):
                reject_mode = "Both Reject"
            elif self.session.acquisition.modal.reject_double_hit:
                reject_mode = "Double Hit Reject"
            elif self.session.acquisition.modal.reject_overload:
                reject_mode = "Overload Reject"
            else:
                reject_mode = "No Reject"
            index = self.reject_combo.findData(reject_mode)
            if index >= 0:
                self.reject_combo.setCurrentIndex(index)
            self.reject_combo.blockSignals(False)
        self._reload_channel_selectors()
        self._update_axis_labels()
        self._refresh_trace_lists_from_available_sources()
        self._apply_netdaq_limits()

    def _set_channel_row(self, row: int, channel: ChannelConfig) -> None:
        enabled_item = QtWidgets.QTableWidgetItem()
        enabled_item.setFlags(enabled_item.flags() | QtCore.Qt.ItemIsUserCheckable)
        enabled_item.setCheckState(
            QtCore.Qt.Checked if channel.enabled else QtCore.Qt.Unchecked
        )
        ref_item = QtWidgets.QTableWidgetItem()
        ref_item.setFlags(ref_item.flags() | QtCore.Qt.ItemIsUserCheckable)
        ref_item.setCheckState(
            QtCore.Qt.Checked if channel.is_reference else QtCore.Qt.Unchecked
        )
        iepe_item = QtWidgets.QTableWidgetItem()
        iepe_item.setFlags(iepe_item.flags() | QtCore.Qt.ItemIsUserCheckable)
        iepe_item.setCheckState(
            QtCore.Qt.Checked if channel.iepe_enabled else QtCore.Qt.Unchecked
        )
        self.channel_table.setItem(row, 0, enabled_item)
        self.channel_table.setItem(row, 1, QtWidgets.QTableWidgetItem(channel.name))
        self.channel_table.setItem(row, 2, QtWidgets.QTableWidgetItem(channel.physical_name))
        self.channel_table.setItem(row, 3, ref_item)
        self.channel_table.setItem(row, 4, iepe_item)
        self.channel_table.setItem(
            row, 5, QtWidgets.QTableWidgetItem(f"{channel.iepe_current_ma:.6g}")
        )
        self.channel_table.setItem(
            row, 6, QtWidgets.QTableWidgetItem(channel.coupling)
        )
        self.channel_table.setItem(
            row, 7, QtWidgets.QTableWidgetItem(f"{channel.sensitivity:.6g}")
        )
        self.channel_table.setItem(row, 8, QtWidgets.QTableWidgetItem(channel.engineering_unit))
        self.channel_table.setItem(
            row, 9, QtWidgets.QTableWidgetItem(f"{channel.full_scale:.6g}")
        )
        self.channel_table.setItem(
            row,
            10,
            QtWidgets.QTableWidgetItem(channel.label or f"Ch {row + 1}"),
        )
        self.channel_table.setItem(
            row, 11, QtWidgets.QTableWidgetItem(f"{channel.offset:.6g}")
        )
        self.channel_table.setItem(
            row, 12, QtWidgets.QTableWidgetItem(channel.per_eu_mode)
        )
        self.channel_table.setItem(
            row, 13, QtWidgets.QTableWidgetItem(f"{channel.db_reference:.6g}")
        )
        self.channel_table.setItem(row, 14, QtWidgets.QTableWidgetItem(""))

    def _read_session_from_widgets(self) -> SessionConfig:
        if (self.controller.backend.__class__.__name__ == "NetDaqBackend"
                and not self._can_save_session()):
            # Running DAQ/processing keeps its start configuration. Display-only
            # range changes remain in the GUI until both workers have stopped.
            return self.controller.state.session
        if self.controller.backend.__class__.__name__ == "NetDaqBackend":
            for row in range(self.channel_table.rowCount()):
                self._sync_netdaq_channel_mode(row)
        previous_channels = {channel.name: channel for channel in self.session.ai_channels}
        channels: list[ChannelConfig] = []
        for row in range(self.channel_table.rowCount()):
            previous = previous_channels.get(self.channel_table.item(row, 1).text())
            channels.append(
                ChannelConfig(
                    enabled=self.channel_table.item(row, 0).checkState() == QtCore.Qt.Checked,
                    name=self.channel_table.item(row, 1).text(),
                    physical_name=self.channel_table.item(row, 2).text(),
                    label=self.channel_table.item(row, 10).text(),
                    is_reference=self.channel_table.item(row, 3).checkState() == QtCore.Qt.Checked,
                    offset=float(self.channel_table.item(row, 11).text()),
                    iepe_enabled=self.channel_table.item(row, 4).checkState() == QtCore.Qt.Checked,
                    iepe_current_ma=float(self.channel_table.item(row, 5).text()),
                    coupling=self.channel_table.item(row, 6).text(),
                    sensitivity=float(self.channel_table.item(row, 7).text()),
                    engineering_unit=self.channel_table.item(row, 8).text(),
                    per_eu_mode=self.channel_table.item(row, 12).text(),
                    db_reference=float(self.channel_table.item(row, 13).text()),
                    full_scale=float(self.channel_table.item(row, 9).text()),
                    min_value=-float(self.channel_table.item(row, 9).text()),
                    max_value=float(self.channel_table.item(row, 9).text()),
                    dc_removal_enabled=previous.dc_removal_enabled if previous else False,
                    dc_removal_cutoff_hz=(
                        previous.dc_removal_cutoff_hz if previous else DEFAULT_DC_REMOVAL_CUTOFF_HZ),
                    dc_removal_configured=previous.dc_removal_configured if previous else False,
                )
            )

        session = self.controller.state.session
        if self.controller.backend.__class__.__name__ == "NetDaqBackend":
            self.controller.backend.apply_dc_removal_defaults(channels)
        session.title = self.session_title_edit.text().strip() or "Untitled Session"
        session.notes = self.session_notes_edit.toPlainText()
        session.ai_channels = channels
        session.ao_channel = self.ao_channel_edit.text().strip() or None
        session.acquisition.sample_rate = self.sample_rate_edit.value()
        session.acquisition.frame_size = self.frame_size_edit.value()
        if hasattr(self, "bandwidth_combo"):
            session.acquisition.bandwidth_hz = self.BANDWIDTH_OPTIONS_HZ.get(
                self.bandwidth_combo.currentText(),
                session.acquisition.sample_rate / 2.56,
            )
        if hasattr(self, "aa_filters_button"):
            session.acquisition.anti_alias_filters_enabled = (
                self.controller.backend.__class__.__name__ not in {"NetDaqBackend", "ReplayBackend"})
        if hasattr(self, "window_combo"):
            session.acquisition.processing_window = self._processing_window_value(
                self.window_combo.currentText()
            )
        if hasattr(self, "overlap_combo"):
            overlap_value = self.overlap_combo.currentData()
            if overlap_value is None:
                overlap_value = {
                    "No Overlap": 0,
                    "50% Overlap": 50,
                    "Max Overlap": 100,
                    "75% Overlap": 75,
                }.get(self.overlap_combo.currentText(), session.acquisition.overlap_percent)
            session.acquisition.overlap_percent = int(overlap_value)
        average_mode = self.average_mode_combo.currentData()
        if average_mode is None:
            average_mode = {
                "线性平均": "linear",
                "指数平均": "exponential",
                "峰值保持": "peak",
                "不平均": "off",
            }.get(self.average_mode_combo.currentText(), self.average_mode_combo.currentText())
        session.acquisition.averaging.mode = str(average_mode)
        session.acquisition.averaging.count = self.average_count_edit.value()
        session.acquisition.overlay_enabled = self.overlay_checkbox.isChecked()
        session.acquisition.reference_channel = (
            self.reference_channel_combo.currentText().strip() or "ai0"
        )
        if not self._first_channel_locked():
            for channel in channels:
                channel.is_reference = channel.name == session.acquisition.reference_channel
        session.acquisition.response_channels = [
            item.text()
            for item in self.response_channel_list.selectedItems()
        ]
        session.acquisition.trigger.mode = self._current_combo_value(self.trigger_mode_combo)
        trigger_mode = session.acquisition.trigger.mode.strip().lower()
        manual_mode = "manual" in trigger_mode
        session.acquisition.trigger.enabled = (
            trigger_mode != "off (free run)"
            and (not manual_mode or self.trigger_enable.isChecked())
        )
        session.acquisition.trigger.source = (
            self.trigger_source_edit.text().strip()
            if session.acquisition.trigger.enabled
            else "immediate"
        )
        session.acquisition.trigger.level = abs(self.trigger_level_edit.value())
        full_scale = self._channel_full_scale_for_trigger(self._trigger_channel_index())
        session.acquisition.trigger.level_percent = session.acquisition.trigger.level / full_scale * 100.0
        session.acquisition.trigger.slope = "either"
        session.acquisition.trigger.pretrigger_samples = self.pretrigger_samples_edit.value()
        session.acquisition.trigger.timeout_seconds = self.trigger_timeout_edit.value()
        session.acquisition.excitation.enabled = self.exc_enable.isChecked()
        session.acquisition.excitation.mode = self.exc_mode_combo.currentText()
        session.acquisition.excitation.amplitude = self.exc_amplitude_edit.value()
        session.acquisition.excitation.offset = self.exc_offset_edit.value()
        session.acquisition.excitation.tone_hz = self.exc_tone_edit.value()
        session.acquisition.excitation.chirp_start_hz = self.exc_chirp_start_edit.value()
        session.acquisition.excitation.chirp_stop_hz = self.exc_chirp_stop_edit.value()
        session.acquisition.modal.enabled = self.modal_enable_checkbox.isChecked()
        session.acquisition.modal.force_window_enabled = self.force_window_checkbox.isChecked()
        session.acquisition.modal.force_window_fraction = (
            self.force_window_fraction_edit.value()
        )
        session.acquisition.modal.exponential_window_enabled = (
            self.exp_window_checkbox.isChecked()
        )
        session.acquisition.modal.exponential_decay_fraction = (
            self.exp_window_decay_edit.value()
        )
        session.acquisition.modal.reject_double_hit = self.reject_double_hit_checkbox.isChecked()
        session.acquisition.modal.double_hit_threshold = (
            self.double_hit_threshold_edit.value()
        )
        session.acquisition.modal.double_hit_delay_fraction = (
            self.double_hit_delay_edit.value()
        )
        session.acquisition.modal.reject_overload = self.reject_overload_checkbox.isChecked()
        return session

    def _apply_device_list(self, devices: list[BackendDevice]) -> None:
        backend = self.controller.backend
        if backend.__class__.__name__ == "ReplayBackend" and backend.source is not None:
            from copy import deepcopy

            self.session.ai_channels = deepcopy(backend.source.channels)
            self.session.acquisition.sample_rate = backend.source.rate
            self.session.acquisition.bandwidth_hz = backend.source.rate / 2.56
            self.session.acquisition.reference_channel = backend.source.names[0]
            self.session.acquisition.response_channels = backend.source.names[1:]
            self._load_session_to_widgets()
        self.device_combo.clear()
        for device in devices:
            self.device_combo.addItem(f"{device.name} ({device.product_type})", device.name)
            self.device_combo.setItemData(self.device_combo.count() - 1, device.product_type,
                                          QtCore.Qt.UserRole + 1)
        preferred = self.controller.preferred_device(devices)
        self._set_device_connected(preferred is not None)
        if preferred is not None:
            for index in range(self.device_combo.count()):
                if self.device_combo.itemData(index) == preferred:
                    self.device_combo.setCurrentIndex(index)
                    break
            self._map_channels_to_selected_device()
            self.device_info_label.setText(f"Device: {preferred}")
        if not devices:
            self.statusBar().showMessage("未找到设备")
        else:
            self.statusBar().showMessage(f"找到 {len(devices)} 个设备")
        self._update_window_title()

    def _refresh_device_descriptions(self, devices: list[BackendDevice]) -> None:
        for device in devices:
            index = self.device_combo.findData(device.name)
            if index >= 0:
                self.device_combo.setItemText(index, f"{device.name} ({device.product_type})")
                self.device_combo.setItemData(index, device.product_type, QtCore.Qt.UserRole + 1)
        self._update_window_title()

    def _refresh_devices(self) -> None:
        try:
            devices = self.controller.list_devices()
        except Exception as exc:
            self.statusBar().showMessage(f"Device refresh failed: {exc}")
            return
        self._apply_device_list(devices)

    def refresh_devices_async(self, *, connection_only: bool = False) -> None:
        if (self._device_refresh_thread is not None or self._acquisition_thread is not None
                or self._recording_thread is not None or self._close_confirmed):
            return
        if self._startup_session_thread is not None:
            return
        append_log("device refresh async: schedule")
        self._device_refresh_connection_only = connection_only
        self._device_refresh_automatic = self._automatic_hardware_detection()
        self._device_refresh_control_state = self._connection_control_state()
        self._pending_hardware_snapshot = None
        self._pending_device_list = None
        if not connection_only and not self._device_refresh_automatic:
            self._set_device_connected(False)
            self.device_combo.clear()
            self.device_combo.addItem("正在加载设备...", None)
            self.refresh_devices_button.setEnabled(False)
            self.statusBar().showMessage("正在只读刷新设备...")
        elif not connection_only:
            self.statusBar().showMessage("正在自动识别 NI USB-4431 / USB2404...")
        thread = QtCore.QThread(self)
        worker = DeviceRefreshWorker(self.controller, automatic=self._device_refresh_automatic)
        worker.moveToThread(thread)
        thread.started.connect(worker.run)
        worker.devices_ready.connect(self._handle_devices_ready)
        worker.error.connect(self._handle_device_refresh_error)
        worker.finished.connect(thread.quit, QtCore.Qt.DirectConnection)
        worker.finished.connect(worker.deleteLater)
        thread.finished.connect(self._device_refresh_finished, QtCore.Qt.QueuedConnection)
        self._device_refresh_thread = thread
        self._device_refresh_worker = worker
        thread.start()

    @QtCore.Slot(object)
    def _handle_devices_ready(self, devices) -> None:
        if getattr(self, "_device_refresh_automatic", False):
            self._pending_hardware_snapshot = devices
            return
        if QtWidgets.QApplication.activePopupWidget() is not None:
            self._pending_device_list = list(devices or [])
            return
        if getattr(self, "_device_refresh_connection_only", False):
            selected = self.device_combo.currentData()
            if selected is None:
                self._apply_device_list(list(devices or []))
                return
            self._set_device_connected(any(device.name == selected for device in (devices or [])))
            self._refresh_device_descriptions(list(devices or []))
            return
        self._apply_device_list(list(devices or []))

    @QtCore.Slot(str)
    def _handle_device_refresh_error(self, message: str) -> None:
        self._set_device_connected(False)
        if getattr(self, "_device_refresh_connection_only", False):
            return
        self.device_combo.clear()
        self.statusBar().showMessage(f"Device refresh failed: {message}")

    @QtCore.Slot()
    def _device_refresh_finished(self) -> None:
        thread = self._device_refresh_thread
        # finished is emitted before native TLS teardown completes. Keep both
        # wrappers alive until wait confirms completion, without blocking the UI.
        if thread is not None and not thread.wait(0):
            QtCore.QTimer.singleShot(10, self._device_refresh_finished)
            return
        # An in-flight poll may finish after a dropdown opens. Keep its result
        # pending until the user finishes choosing instead of rebuilding editors.
        if not self._close_confirmed and QtWidgets.QApplication.activePopupWidget() is not None:
            QtCore.QTimer.singleShot(100, self._device_refresh_finished)
            return
        if thread is not None:
            thread.deleteLater()
        self._device_refresh_thread = None
        self._device_refresh_worker = None
        pending_devices = self._pending_device_list
        self._pending_device_list = None
        if pending_devices is not None:
            self._handle_devices_ready(pending_devices)
        snapshot = self._pending_hardware_snapshot
        self._pending_hardware_snapshot = None
        if snapshot is not None:
            self._apply_hardware_snapshot(snapshot)
        self.refresh_devices_button.setEnabled(True)
        unchanged = (getattr(self, "_device_refresh_connection_only", False)
                     and self._device_refresh_control_state == self._connection_control_state())
        self._device_refresh_control_state = None
        if not unchanged:
            self._apply_netdaq_limits()
        if snapshot is not None and not self.auto_device_action.isChecked() and not self._close_confirmed:
            QtCore.QTimer.singleShot(0, self.refresh_devices_async)
        else:
            self._resume_pending_acquisition()

    def _connection_control_state(self) -> tuple:
        """Passive status polls need not reload unchanged channel editors."""
        backend = self.controller.backend
        return (
            id(backend), id(getattr(backend, "profile", None)),
            self.device_combo.currentData(), self.channel_table.rowCount(),
            self.device_status_light.property("connected"), self._auto_hardware_presence,
            getattr(backend, "ready", True), getattr(backend, "stop_uncertain", False),
        )

    def _connection_preferences(self) -> dict:
        try:
            result = json.loads(self._ui_settings_path.read_text(encoding="utf-8"))
            return result if isinstance(result, dict) else {}
        except (OSError, ValueError):
            return {}

    def _write_connection_preferences(self, **values) -> None:
        payload = self._connection_preferences()
        payload.update(values)
        self._ui_settings_path.parent.mkdir(parents=True, exist_ok=True)
        self._ui_settings_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")

    def _hardware_backend_key(self) -> str:
        backend = self.controller.backend
        if backend.__class__.__name__ == "NIDaqBackend":
            return "ni"
        if backend.__class__.__name__ == "NetDaqBackend" and backend.settings.transport == "usb":
            return "usb"
        return ""

    def _automatic_hardware_detection(self) -> bool:
        return bool(self.auto_device_action.isChecked() and self._hardware_backend_key()
                    and not getattr(self.controller.backend, "stop_uncertain", False))

    def _auto_device_toggled(self, enabled: bool) -> None:
        try:
            self._write_connection_preferences(auto_device_detection=enabled)
        except OSError as exc:
            self.statusBar().showMessage(f"自动识别设置无法保存：{exc}")
        self._auto_hardware_presence = None
        self._apply_netdaq_limits()
        if enabled and self._acquisition_thread is None and self._recording_thread is None:
            self.refresh_devices_async()

    def _usbdaq_preferences(self):
        from python_vna.daq.netdaq import NetDaqSettings

        backend = self.controller.backend
        if backend.__class__.__name__ == "NetDaqBackend" and backend.settings.transport == "usb":
            return backend.settings
        preferences = self._connection_preferences()
        value = preferences.get("usbdaq", preferences.get("netdaq", {}))
        try:
            settings = NetDaqSettings(**value)
            if settings.transport == "usb":
                return settings
        except (ValueError, TypeError, RuntimeError):
            pass
        return NetDaqSettings(transport="usb")

    def _apply_hardware_snapshot(self, snapshot: dict) -> None:
        if (not self._automatic_hardware_detection() or self._close_confirmed
                or self._acquisition_thread is not None or self._recording_thread is not None
                or self._startup_session_thread is not None
                or QtWidgets.QApplication.activeModalWidget() is not None):
            return
        current = self._hardware_backend_key()
        settings = self._usbdaq_preferences()
        choice = choose_hardware_backend(
            snapshot, preferred=self._connection_preferences().get("last_hardware_backend", ""),
            current=current, usb_index=settings.usb_index)
        if choice is None:
            self._auto_hardware_presence = False
            self.device_combo.clear()
            self._set_device_connected(False)
            errors = snapshot.get("errors", {})
            self.statusBar().showMessage(
                "未检测到采集设备" + ("；" + "；".join(errors.values()) if errors else ""))
            return
        profile_error = ""
        if choice == "usb" and current != "usb" and settings.profile_path:
            from dataclasses import replace
            from python_vna.daq.netdaq import NetDaqProfile

            try:
                if NetDaqProfile.load(settings.profile_path).transport != "usb":
                    raise ValueError("配置文件不是 USB 设备配置")
            except Exception as exc:
                profile_error = f"已检测到 USB2404，但原配置不可用：{exc}；请在设备连接中重新选择配置。"
                settings = replace(settings, profile_path="")
        if choice != current:
            if not self._backend_changed("netdaq" if choice == "usb" else "ni",
                                         netdaq_settings=settings, refresh=False):
                return
        self._auto_hardware_presence = True
        if choice == "ni":
            devices = snapshot["ni_devices"]
        else:
            backend = self.controller.backend
            profile = backend.profile
            iepe = bool(profile and any(
                entry["input_mode"] == "iepe" or profile.has_usb_coupling_control(i)
                for i, entry in enumerate(profile.channels)))
            devices = [BackendDevice(
                backend.device_name,
                f"{profile.model}（USB 已检测）" if profile else "USB2404 候选设备（需选择配置）",
                [f"{backend.device_name}/ai{i}" for i in range(len(profile.channels))] if profile else [],
                [], BackendCapability(supports_iepe=iepe,
                                      supports_analog_trigger=bool(profile),
                                      supports_pretrigger=bool(profile),
                                      max_ai_sample_rate=profile.max_sample_rate if profile else None))]
        selected = self.device_combo.currentData()
        # Passive refresh must not reload defaults or reset edits every five seconds.
        names = [device.name for device in devices]
        existing = [self.device_combo.itemData(i) for i in range(self.device_combo.count())]
        if existing != names or selected not in names:
            self._apply_device_list(devices)
            if selected in names and self.device_combo.currentData() != selected:
                self.device_combo.setCurrentIndex(self.device_combo.findData(selected))
                self._map_channels_to_selected_device()
        else:
            self._set_device_connected(True)
            self._refresh_device_descriptions(devices)
        try:
            from dataclasses import asdict

            values = {"last_hardware_backend": choice}
            if (choice == "usb" and not profile_error
                    and (settings.profile_path or not self._connection_preferences().get("usbdaq"))):
                values["usbdaq"] = asdict(settings)
            if any(self._connection_preferences().get(key) != value for key, value in values.items()):
                self._write_connection_preferences(**values)
        except OSError as exc:
            append_log(f"automatic device preference save failed: {exc}")
        if choice == "usb" and not self.controller.backend.ready:
            self.statusBar().showMessage(
                profile_error or "已检测到 USB2404；请在文件 / 设备连接中选择已保存的 USB 配置。")

    def _netdaq_preferences(self):
        from python_vna.daq.netdaq import NetDaqSettings

        if self.controller.backend.__class__.__name__ == "NetDaqBackend":
            settings = self.controller.backend.settings
            if settings.transport == "usb" and not settings.profile_path:
                try:
                    saved = NetDaqSettings(**self._connection_preferences().get("usbdaq", {}))
                    if saved.transport == "usb":
                        return saved
                except (ValueError, TypeError, RuntimeError):
                    pass
            return settings
        try:
            payload = json.loads(self._ui_settings_path.read_text(encoding="utf-8"))
            return NetDaqSettings(**payload.get("netdaq", {}))
        except (OSError, ValueError, TypeError, AttributeError, RuntimeError):
            return NetDaqSettings()

    def _open_device_connection(self) -> None:
        if (self._acquisition_thread is not None or self._recording_thread is not None
                or self._device_refresh_thread is not None):
            self.statusBar().showMessage("请等待采集或设备查询结束后再修改连接")
            return
        from dataclasses import asdict
        from python_vna.ui.netdaq_settings import DeviceConnectionDialog

        names = {"NIDaqBackend": "ni", "NetDaqBackend": "netdaq"}
        current = names.get(self.controller.backend.__class__.__name__, "simulated")
        dialog = DeviceConnectionDialog(current, self._netdaq_preferences(), self)
        if dialog.exec() != QtWidgets.QDialog.Accepted:
            return
        settings = dialog.settings()
        try:
            try:
                payload = json.loads(self._ui_settings_path.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                payload = {}
            if not isinstance(payload, dict):
                payload = {}
            payload["netdaq"] = asdict(settings)
            if dialog.backend_combo.currentText() == "netdaq" and settings.transport == "usb":
                payload["usbdaq"] = asdict(settings)
            self._ui_settings_path.parent.mkdir(parents=True, exist_ok=True)
            self._ui_settings_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
        except OSError as exc:
            self.statusBar().showMessage(f"连接设置无法保存：{exc}")
            return
        self.backend_combo.blockSignals(True)
        self.backend_combo.setCurrentText(dialog.backend_combo.currentText())
        self.backend_combo.blockSignals(False)
        self._backend_changed(dialog.backend_combo.currentText(), settings)

    def _offline_tools_idle(self):
        if (self._acquisition_thread is not None or self._recording_thread is not None
                or self._device_refresh_thread is not None or self._startup_session_thread is not None):
            self.statusBar().showMessage("请先停止采集并等待设备查询结束")
            return False
        return True

    def _configure_dc_removal(self):
        if not self._offline_tools_idle():
            return
        if self.controller.backend.__class__.__name__ not in {"NetDaqBackend", "ReplayBackend"}:
            self.statusBar().showMessage("软件自动去直流用于 NetDAQ / USB 和离线回放；NI 使用设备耦合配置")
            return
        from python_vna.ui.offline_daq_tools import DcRemovalDialog

        session = self._read_session_from_widgets()
        dialog = DcRemovalDialog(session, self)
        if dialog.exec() == QtWidgets.QDialog.Accepted:
            session.ai_channels = dialog.channels
            if dialog.clear_baselines_requested:
                reset = getattr(self.controller.backend, "reset_dc_baselines", None)
                if callable(reset):
                    reset()
            self._load_session_to_widgets()
            enabled = [f"{c.name} ({c.dc_removal_cutoff_hz:g} Hz)"
                       for c in session.ai_channels if c.enabled and c.dc_removal_enabled]
            self.statusBar().showMessage(
                "下次采集自动去直流：" + ("、".join(enabled) if enabled else "关闭"))

    def _import_dasp_parameters(self):
        if not self._offline_tools_idle():
            return
        from python_vna.daq.dasp_import import apply_dasp_channels
        from python_vna.ui.offline_daq_tools import DaspImportDialog

        path, _ = QtWidgets.QFileDialog.getOpenFileName(
            self, "导入 DASP 参数", str(self._last_vna_directory), "DASP 参数 (*.ini *.par)")
        if not path:
            return
        try:
            dialog = DaspImportDialog(
                path, self, channel_names=[channel.name for channel in self.session.ai_channels])
            if dialog.exec() == QtWidgets.QDialog.Accepted:
                session = self._read_session_from_widgets()
                selected = dialog.selected_channels()
                apply_dasp_channels(session.ai_channels, selected)
                self._load_session_to_widgets()
                self._reload_channel_selectors(include_new_responses=True)
                self.statusBar().showMessage(f"已导入 {len(selected)} 个通道的传感器参数，硬件配置保持原值")
                self._last_vna_directory = Path(path).parent
        except Exception as exc:
            QtWidgets.QMessageBox.warning(self, "DASP 参数未导入", str(exc))

    def _open_replay_file(self):
        if not self._offline_tools_idle():
            return
        path, _ = QtWidgets.QFileDialog.getOpenFileName(
            self, "离线回放", str(self._last_vna_directory),
            "采集数据 (*.vna *.mat *.par *.sts *.json *.bin *.dat *.zip)")
        if path:
            self._activate_replay(path)

    def _open_replay_folder(self):
        if not self._offline_tools_idle():
            return
        path = QtWidgets.QFileDialog.getExistingDirectory(self, "离线回放记录目录", str(self._last_vna_directory))
        if path:
            self._activate_replay(path)

    def _activate_replay(self, path):
        self._replay_path = str(path)
        self._backend_changed("replay")
        self.backend_combo.blockSignals(True)
        self.backend_combo.setCurrentText("replay")
        self.backend_combo.blockSignals(False)

    def _show_acquisition_quality(self):
        if not self._offline_tools_idle():
            return
        from python_vna.ui.offline_daq_tools import QualityReportDialog

        quality = self.controller.quality
        if not quality.frames:
            self.statusBar().showMessage("尚无采集统计，请先完成一次采集或离线回放")
            return
        report = quality.report()
        dialog = QualityReportDialog(report, self._last_export_directory, self)
        dialog.exec()
        self._last_export_directory = dialog._directory

    def _apply_netdaq_limits(self) -> None:
        backend = self.controller.backend
        netdaq = backend.__class__.__name__ == "NetDaqBackend"
        replay = backend.__class__.__name__ == "ReplayBackend"
        self.dc_removal_action.setEnabled(netdaq or replay)
        host_trigger_ready = replay or (netdaq and backend.ready)
        if netdaq and not host_trigger_ready:
            self.trigger_mode_combo.setCurrentIndex(self.trigger_mode_combo.findData("Off (Free Run)"))
            self.trigger_enable.setChecked(False)
        if netdaq or replay:
            self.exc_enable.setChecked(False)
        self._sync_trigger_arm_button()
        if netdaq and not host_trigger_ready:
            self.trigger_enable.setEnabled(False)
        self.trigger_mode_combo.setEnabled(not netdaq or host_trigger_ready)
        self.exc_enable.setEnabled(not (netdaq or replay))
        if netdaq:
            for row in range(self.channel_table.rowCount()):
                self._sync_netdaq_channel_mode(row)
        elif hasattr(self, "channel_list"):
            self._restore_channel_hardware_labels()
            valid = 0 <= self.channel_list.currentRow() < self.channel_table.rowCount()
            for widget in (self.channel_iepe_checkbox, self.channel_iepe_current_edit,
                           self.channel_coupling_combo, self.channel_full_scale_combo,
                           self.channel_offset_edit, self.channel_physical_edit,
                           self.channel_reference_checkbox):
                widget.setEnabled(valid)
            for name, tooltip in self.__dict__.pop("_netdaq_editor_tooltips", {}).items():
                getattr(self, name).setToolTip(tooltip)
            self._sync_channel_grid()
            self.channel_iepe_checkbox.setText("IEPE")
            self.channel_iepe_checkbox.setToolTip("")
            self.channel_iepe_current_edit.setSpecialValueText("")
            self.channel_iepe_current_edit.setToolTip("")
            if hasattr(self, "_dasp_original_range_tooltips"):
                self.channel_coupling_combo.setToolTip(self._dasp_original_range_tooltips[0])
                self.channel_full_scale_combo.setToolTip(self._dasp_original_range_tooltips[1])
                del self._dasp_original_range_tooltips
        if hasattr(self, "excitation_enabled_action"):
            self.excitation_enabled_action.setEnabled(not (netdaq or replay))
        self.trigger_mode_combo.setToolTip(
            "Avg 使用主机软件绝对阈值触发，支持 Delay；非设备硬件触发，Inst/Record 自由运行"
            if host_trigger_ready else ("缺少有效设备配置，只能只读探测" if netdaq else ""))
        idle = self._acquisition_thread is None and self._recording_thread is None
        if idle:
            ready = not netdaq or backend.ready
            if self._automatic_hardware_detection() and self._auto_hardware_presence is False:
                ready = False
            for button in (self.start_button, self.avg_button, self.record_button):
                button.setEnabled(ready)
                if netdaq and backend.stop_uncertain:
                    button.setToolTip("设备停止未确认；请检查设备状态后重新应用连接设置")
                elif netdaq:
                    button.setToolTip(
                        "NetDAQ 缺少有效设备配置，只能只读探测" if not ready else
                        ("DASP 参数兼容：DC/IEPE 可选；电压为标称换算，IEPE 电流未知"
                         if any(backend.profile.has_usb_coupling_control(i)
                                for i in range(len(backend.profile.channels))) else
                         "DASP 参数兼容采集：工程量使用原参数，电气模式及 IEPE 未独立核实")
                        if backend.profile.qualification == "dasp_parameters" else button.text())
        self.backend_combo.setToolTip("NetDAQ 为实验性后端，需在文件 / 设备连接中配置")
        self._sync_usb_mode_editability()
        if self._pending_acquisition_request is not None:
            self._lock_pending_acquisition_controls()

    def _sync_backend_config_controls(self) -> None:
        if not hasattr(self, "excitation_setup_page") or not hasattr(self, "overlap_combo"):
            return
        backend = self.controller.backend
        netdaq = backend.__class__.__name__ == "NetDaqBackend"
        replay = backend.__class__.__name__ == "ReplayBackend"
        managed = netdaq or replay
        idle = self._acquisition_thread is None and self._recording_thread is None
        host_ready = replay or (netdaq and backend.ready)
        host_trigger = host_ready and self._current_combo_value(self.trigger_mode_combo) != "Off (Free Run)"
        tooltips = self.__dict__.setdefault("_backend_control_tooltips", {})

        def control(name, enabled, tooltip=None):
            widget = getattr(self, name, None)
            if widget is None:
                return
            if managed:
                tooltips.setdefault(name, widget.toolTip())
                widget.setEnabled(enabled)
                if tooltip is not None:
                    widget.setToolTip(tooltip)
            elif name in tooltips:
                widget.setToolTip(tooltips.pop(name))
                widget.setEnabled(True)

        ao_note = "当前后端不支持 AO 输出，这些激励设置不会下发。"
        for name in ("excitation_setup_page", "setup_action", "excitation_enabled_action"):
            control(name, False, ao_note)
        for name in ("bandwidth_combo", "sample_rate_edit", "frame_size_edit", "frame_size_slider",
                     "average_mode_combo", "average_count_edit", "average_count_slider",
                     "window_combo", "reject_combo", "channel_grid", "channel_enabled_checkbox",
                     "channel_label_edit", "channel_sensitivity_edit", "channel_unit_edit",
                     "channel_per_eu_combo", "channel_db_ref_edit", "channel_set_all_checkbox",
                     "channel_copy_first_button", "channel_apply_button"):
            control(name, idle)
        control("dc_removal_action", idle, "连续高通只在主机处理；采集中不能修改截止频率。")
        control("channel_auto_range_button", not netdaq and idle,
                "USB/NetDAQ 不能通过此按钮设置硬件自动量程。")
        for name in ("trigger_mode_combo", "trigger_source_combo", "trigger_level_edit",
                     "trigger_level_percent_combo", "pretrigger_samples_edit",
                     "trigger_delay_slider", "trigger_timeout_edit"):
            control(name, host_ready and idle)
        control("overlap_combo", idle and not host_trigger,
                "主机触发按独立事件取帧，不应用 overlap；Inst 自由运行时可使用重叠。"
                if host_trigger else
                "主机重叠处理用于瞬时/平均帧；连续记录始终保存连续原始电压。")
        if host_trigger and idle and self.overlap_combo.currentData() != 0:
            self.overlap_combo.setCurrentIndex(self.overlap_combo.findData(0))
        if managed:
            self.pretrigger_samples_edit.setRange(-99, 100)
            self.trigger_delay_slider.setRange(-99, 100)
            if not host_ready or not idle:
                self.trigger_enable.setEnabled(False)
            if netdaq:
                if idle and backend.profile is not None:
                    self.__dict__.setdefault("_pre_netdaq_sample_rate_maximum", self.sample_rate_edit.maximum())
                    self.sample_rate_edit.setMaximum(backend.profile.max_sample_rate)
                for index in range(self.bandwidth_combo.count()):
                    item = self.bandwidth_combo.model().item(index)
                    requested = self.BANDWIDTH_OPTIONS_HZ[self.bandwidth_combo.itemText(index)] * 2.56
                    try:
                        backend.preview_timing(requested)
                    except DaqBackendError as exc:
                        item.setEnabled(False)
                        item.setToolTip(str(exc))
                    else:
                        item.setEnabled(True)
                        item.setToolTip("")
                self.bandwidth_combo.setToolTip(
                    "BW 设置分析带宽，并以 2.56 × BW 请求采样率；实际采样率由设备分频决定。\n"
                    "不是可编程硬件低通截止频率；本设备尚无已确认的低通设置命令。")
                self.frame_size_edit.setToolTip(
                    "主机每帧读取/处理的样本数，FFT 和触发窗口均使用此值。\n"
                    "设备仍连续送数；Record 每帧写盘，不在达到此点数后自动停止。")
                self.aa_filters_button.setToolTip(
                    "USB2404 的硬件抗混叠滤波状态和可调截止频率尚未确认，不能由此按钮设置。")
            self._sync_host_trigger_source()
            available = set(self._enabled_channel_names())
            for index in range(self.trigger_source_combo.count()):
                text = self.trigger_source_combo.itemText(index)
                if text.startswith("Ch") and text[2:].isdigit():
                    self.trigger_source_combo.model().item(index).setEnabled(
                        f"ai{int(text[2:]) - 1}" in available)
        else:
            self.dc_removal_action.setEnabled(False)
            self.pretrigger_samples_edit.setRange(-65536, 65536)
            self.trigger_delay_slider.setRange(-100, 100)
            maximum = self.__dict__.pop("_pre_netdaq_sample_rate_maximum", None)
            if maximum is not None:
                self.sample_rate_edit.setMaximum(maximum)
            for index in range(self.bandwidth_combo.count()):
                item = self.bandwidth_combo.model().item(index)
                item.setEnabled(True)
                item.setToolTip("")
            self.aa_filters_button.setToolTip(
                "NI USB-4431 的抗混叠滤波由 DAQmx 管理，此处不能手动切换。")
            for index in range(self.trigger_source_combo.count()):
                self.trigger_source_combo.model().item(index).setEnabled(True)
        self._update_frequency_readout()

    def _backend_changed(self, backend_name: str, netdaq_settings=None, *, refresh: bool = True) -> bool:
        append_log(f"backend changed: begin {backend_name}")
        if self._startup_session_thread is not None:
            self.statusBar().showMessage("正在加载设备默认配置，请稍候")
            return False
        if (self._acquisition_thread is not None or self._recording_thread is not None
                or self._device_refresh_thread is not None):
            self._stop_acquisition()
            return False
        from python_vna.app import build_backend

        try:
            if backend_name == "netdaq":
                backend = build_backend("netdaq", netdaq_settings=netdaq_settings or self._netdaq_preferences())
            elif backend_name == "replay":
                backend = build_backend("replay", replay_path=getattr(self, "_replay_path", None))
            else:
                backend = build_backend(backend_name)
        except Exception as exc:
            self.statusBar().showMessage(str(exc))
            return False
        from copy import deepcopy

        previous_key = self._hardware_backend_key()
        try:
            if previous_key:
                self._read_session_from_widgets()
                self._hardware_session_cache[self._hardware_session_key()] = deepcopy(self.session)
            self.controller.close()
        except Exception as exc:
            self._set_device_connected(False)
            self.statusBar().showMessage(f"设备资源尚未释放，未切换连接：{exc}")
            return False
        self.controller.backend = backend
        self.device_combo.clear()
        next_key = self._hardware_backend_key()
        session_key = self._hardware_session_key()
        if next_key:
            config = self._hardware_session_cache.get(session_key)
            if config is not None:
                config = deepcopy(config)
                config.title, config.notes = self.session.title, self.session.notes
                self.session = config
            else:
                config = default_session_config()
                config.title, config.notes = self.session.title, self.session.notes
                self.session = config
            self.controller.state.session = self.session
        if next_key == "usb" and session_key not in self._hardware_session_cache:
            self._apply_backend_sensor_defaults()
        self._auto_hardware_presence = None
        with QtCore.QSignalBlocker(self.backend_combo):
            self.backend_combo.setCurrentText(backend_name)
        self._load_session_to_widgets()
        self._apply_netdaq_limits()
        self._update_window_title()
        if next_key:
            try:
                self._write_connection_preferences(last_hardware_backend=next_key)
            except OSError as exc:
                append_log(f"device preference save failed: {exc}")
        append_log(f"backend changed: end {backend_name}")
        if next_key and session_key not in self._hardware_session_cache:
            self.load_startup_session_async(preserve_context=True)
        if refresh:
            if self._startup_session_thread is not None:
                self._refresh_after_device_default = True
            else:
                self.refresh_devices_async()
        return True

    def _hardware_session_key(self):
        key = self._hardware_backend_key()
        if key == "usb":
            settings = self.controller.backend.settings
            return (key, settings.usb_index, settings.profile_path)
        return key

    def _apply_backend_sensor_defaults(self) -> None:
        backend = self.controller.backend
        if (backend.__class__.__name__ == "NetDaqBackend" and backend.profile is not None
                and backend.profile.qualification == "dasp_parameters"):
            from python_vna.daq.dasp_profile import apply_dasp_profile_sensors

            apply_dasp_profile_sensors(self.session.ai_channels, backend.profile)
            for index, channel in enumerate(self.session.ai_channels[:len(backend.profile.channels)]):
                if backend.profile.has_usb_coupling_control(index):
                    channel.coupling = backend.profile.channels[index]["options"][0]["coupling"]
                    channel.iepe_enabled = channel.coupling == "bias"
                    channel.iepe_current_ma = 0
            backend.apply_dc_removal_defaults(self.session.ai_channels)

    def _map_channels_to_selected_device(self) -> None:
        device_name = self.device_combo.currentData()
        if not device_name:
            return
        ao_name = f"{device_name}/ao0"
        self.ao_channel_edit.setText(ao_name)
        for row in range(self.channel_table.rowCount()):
            channel_name = self.channel_table.item(row, 1).text()
            self.channel_table.item(row, 2).setText(f"{device_name}/{channel_name}")
            backend = self.controller.backend
            if backend.__class__.__name__ == "NetDaqBackend" and backend.profile is not None:
                if row >= len(backend.profile.channels):
                    self.channel_table.item(row, 0).setCheckState(QtCore.Qt.Unchecked)
        current_row = self.channel_list.currentRow() if hasattr(self, "channel_list") else -1
        self._load_channel_editor_from_row(current_row)
        self._reload_channel_selectors()

    def _reload_channel_selectors(self, *, include_new_responses: bool = False) -> None:
        channels = []
        for row in range(self.channel_table.rowCount()):
            if self.channel_table.item(row, 0).checkState() == QtCore.Qt.Checked:
                channels.append(self.channel_table.item(row, 1).text())

        self.reference_channel_combo.blockSignals(True)
        self.reference_channel_combo.clear()
        self.reference_channel_combo.addItems(channels)
        reference = self.session.acquisition.reference_channel
        if reference in channels:
            self.reference_channel_combo.setCurrentText(reference)
        elif channels:
            self.reference_channel_combo.setCurrentText(channels[0])
        self.reference_channel_combo.blockSignals(False)

        self.response_channel_list.clear()
        selected_responses = set(self.session.acquisition.response_channels)
        current_reference = self.reference_channel_combo.currentText()
        available_responses = [channel for channel in channels if channel != current_reference]
        if include_new_responses:
            selected_responses.update(available_responses)
        for channel in channels:
            if channel == current_reference:
                continue
            item = QtWidgets.QListWidgetItem(channel)
            self.response_channel_list.addItem(item)
            if channel in selected_responses:
                item.setSelected(True)
        if not self.response_channel_list.selectedItems():
            for index in range(self.response_channel_list.count()):
                self.response_channel_list.item(index).setSelected(True)
        self._sync_host_trigger_source()
        self._refresh_trace_lists_from_available_sources()

    def _sync_host_trigger_source(self) -> None:
        if self._first_channel_locked() or not hasattr(self, "trigger_source_combo"):
            return
        channels = self._enabled_channel_names()
        source = self.trigger_source_edit.text().strip()
        if not channels or source == "immediate":
            return
        if source not in channels:
            source = channels[0]
            self.trigger_source_edit.setText(source)
        if re.fullmatch(r"ai\d+", source):
            self.trigger_source_combo.setCurrentText(f"Ch{int(source[2:]) + 1}")

    def _enabled_channel_names(self) -> list[str]:
        channels: list[str] = []
        for row in range(self.channel_table.rowCount()):
            if self.channel_table.item(row, 0).checkState() == QtCore.Qt.Checked:
                channels.append(self.channel_table.item(row, 1).text())
        return channels

    def _selected_response_names(self) -> list[str]:
        if hasattr(self, "response_channel_list") and self.response_channel_list.count():
            selected = [
                item.text()
                for item in self.response_channel_list.selectedItems()
            ]
            if selected:
                return selected
        responses = list(self.session.acquisition.response_channels)
        if responses:
            return responses
        reference = self._current_reference_name()
        return [name for name in self._enabled_channel_names() if name != reference]

    def _current_reference_name(self) -> str:
        if hasattr(self, "reference_channel_combo"):
            reference = self.reference_channel_combo.currentText().strip()
            if reference:
                return reference
        return self.session.acquisition.reference_channel or "ai0"

    def _configured_trace_names_for_display(self, display_mode: str) -> list[str]:
        channels = self._enabled_channel_names()
        if display_mode in {
            "time",
            "autospectrum",
            "cumulative_psd",
            "foundation_vibration",
            "fft",
            "auto_correlation",
        }:
            return channels
        reference = self._current_reference_name()
        responses = [
            name for name in self._selected_response_names()
            if name and name != reference
        ]
        if not responses:
            responses = [name for name in channels if name != reference]
        pairs = [f"{reference}->{response}" for response in responses]
        if display_mode in {
            "frf",
            "coherence",
            "dynamic_stiffness",
            "cross_spectrum",
            "cross_correlation",
            "impulse_response",
        }:
            return pairs
        return channels

    @staticmethod
    def _measurement_trace_names_for_display(measurement, display_mode: str) -> list[str]:
        if measurement is None:
            return []
        if display_mode == "time":
            return list(measurement.time_data.get("channels", {}).keys())
        if display_mode in {"autospectrum", "cumulative_psd", "foundation_vibration"}:
            return list(measurement.spectra.get("autospectrum", {}).keys())
        if display_mode == "fft":
            return list(measurement.spectra.get("fft", {}).keys())
        if display_mode in {"frf", "dynamic_stiffness"}:
            return list(measurement.frf.keys())
        if display_mode == "coherence":
            return list(measurement.coherence.keys())
        if display_mode == "cross_spectrum":
            return list(measurement.cross_spectra.keys())
        if display_mode in {"auto_correlation", "cross_correlation"}:
            return list(measurement.correlations.keys())
        if display_mode == "impulse_response":
            return list(measurement.impulse_responses.keys())
        return []

    def _available_trace_names_for_key(self, key: str) -> list[str]:
        display_mode = self._effective_display_mode_for_key(key)
        measurement = self.controller.state.measurement
        names = self._measurement_trace_names_for_display(measurement, display_mode)
        if names:
            return names
        return self._configured_trace_names_for_display(display_mode)

    def _refresh_trace_lists_from_available_sources(self) -> None:
        if not hasattr(self, "top_trace_list") or not hasattr(self, "bottom_trace_list"):
            return
        for key in ("top", "bottom"):
            names = self._available_trace_names_for_key(key)
            combo = self._trace_combo_for_key(key)
            preferred = self._active_trace_names.get(key)
            if preferred not in names:
                preferred = names[0] if names else None
            self._active_trace_names[key] = preferred
            self._populate_trace_combo(combo, key, names, preferred)
            strip_combo = self.top_trace_strip_combo if key == "top" else self.bottom_trace_strip_combo
            self._populate_trace_combo(strip_combo, key, names, preferred)
            self._sync_trace_list_items(self._trace_list_for_key(key), key, names)

    def _start_acquisition(self) -> None:
        self._start_run(average_run=False)

    def _start_average_acquisition(self) -> None:
        self._start_run(average_run=True)

    def _lock_pending_acquisition_controls(self) -> None:
        for button in (self.start_button, self.avg_button, self.record_button,
                       self.backend_combo, self.device_combo, self.refresh_devices_button):
            button.setEnabled(False)
        self.stop_button.setEnabled(True)

    def _defer_acquisition(self, mode: str) -> bool:
        if self._device_refresh_thread is None and self._startup_session_thread is None:
            return False
        self._pending_acquisition_request = mode
        self._lock_pending_acquisition_controls()
        label = {"inst": "瞬时采集", "avg": "平均采集", "record": "连续记录"}[mode]
        message = f"正在等待读取设备配置，完成后自动开始{label}；可点停止取消"
        self.run_info_label.setText(message)
        self.statusBar().showMessage(message)
        return True

    def _resume_pending_acquisition(self) -> None:
        if (self._pending_acquisition_request is None or self._close_confirmed
                or self._device_refresh_thread is not None or self._startup_session_thread is not None):
            return
        mode = self._pending_acquisition_request
        self._pending_acquisition_request = None
        self.backend_combo.setEnabled(True)
        self.device_combo.setEnabled(True)
        self.stop_button.setEnabled(False)
        self._apply_netdaq_limits()
        if not self.start_button.isEnabled() or (
                self._hardware_backend_key() and self.device_combo.currentData() is None):
            self.statusBar().showMessage("设备或配置尚不可用，本次采集未开始")
            self.run_info_label.setText("State: idle")
            return
        if mode == "record":
            self._start_continuous_recording()
        else:
            self._start_run(average_run=mode == "avg")

    def _start_continuous_recording(self) -> None:
        if self._acquisition_thread is not None or self._recording_thread is not None:
            return
        if self._defer_acquisition("record"):
            return
        parent_dir = get_existing_directory(
            self,
            "Select Continuous Recording Folder",
            str(self._last_recording_parent_directory),
        )
        if not parent_dir:
            return
        self._last_recording_parent_directory = Path(parent_dir)
        output_dir = available_recording_directory(parent_dir)
        self._map_channels_to_selected_device()
        self._reload_channel_selectors(include_new_responses=True)
        self.average_count_edit.interpretText()
        session = self._read_session_from_widgets()
        self._prepare_trace_selection_for_acquisition()
        self._clear_runtime_axis_ranges()
        self._pending_measurement = None
        self._plot_update_scheduled = False
        self._stop_requested_for_current_run = False
        self._first_hit_locked_channel = None
        self._first_hit_axis_overrides = set()
        device_name = self.device_combo.currentData()
        worker = ContinuousRecordingWorker(
            self.controller,
            device_name,
            output_dir,
        )
        stop_event = self._worker_stop_event(worker)
        thread = QtCore.QThread(self)
        worker.moveToThread(thread)
        thread.started.connect(worker.run)
        worker.started.connect(self._recording_started)
        worker.preview_ready.connect(self._handle_recording_preview)
        worker.recording_status.connect(self._handle_recording_status)
        worker.status_changed.connect(self.run_info_label.setText)
        worker.error.connect(self._handle_worker_error)
        worker.finished.connect(self._recording_worker_finished)
        worker.finished.connect(thread.quit, QtCore.Qt.DirectConnection)
        worker.finished.connect(worker.deleteLater)
        thread.finished.connect(self._recording_thread_finished)
        thread.finished.connect(thread.deleteLater)
        self._recording_worker = worker
        self._recording_thread = thread
        self._recording_stop_event = stop_event
        self._recording_output_dir = output_dir
        self._sync_usb_mode_editability()
        self.start_button.setEnabled(False)
        self.avg_button.setEnabled(False)
        self.record_button.setEnabled(False)
        self.stop_button.setEnabled(True)
        self.backend_combo.setEnabled(False)
        self.device_combo.setEnabled(False)
        self.refresh_devices_button.setEnabled(False)
        self.average_progress.hide()
        self.run_info_label.setText("State: starting record")
        self.device_info_label.setText(f"Device: {device_name}")
        self.statusBar().showMessage(f"Starting continuous recording to {output_dir}")
        thread.start()

    def _clear_runtime_axis_ranges(self) -> None:
        for key in ("top", "bottom"):
            self._manual_x_ranges[key] = None
            self._manual_y_ranges[key] = None
            self._auto_y_follow_visible_x[key] = True

    def _prepare_trace_selection_for_acquisition(self) -> None:
        for key in ("top", "bottom"):
            if self._trace_checks_user_modified.get(key, False):
                continue
            display_mode = self._effective_display_mode_for_key(key)
            names = self._configured_trace_names_for_display(display_mode)
            if names:
                self._preferred_trace_checks[key] = set(names)

    def _start_run(self, average_run: bool) -> None:
        if self._acquisition_thread is not None or self._recording_thread is not None:
            return
        if self._defer_acquisition("avg" if average_run else "inst"):
            return
        self._map_channels_to_selected_device()
        self._reload_channel_selectors(include_new_responses=True)
        self.average_count_edit.interpretText()
        session = self._read_session_from_widgets()
        self._prepare_trace_selection_for_acquisition()
        if not average_run:
            session.acquisition.trigger.enabled = False
            session.acquisition.trigger.source = "immediate"
        try:
            validate_first_hit_source(session.acquisition, average_run)
        except ValueError as exc:
            self.statusBar().showMessage(str(exc))
            return
        if "manual" in session.acquisition.trigger.mode.strip().lower() and not session.acquisition.trigger.enabled:
            self.run_info_label.setText("State: waiting for arm")
            self.statusBar().showMessage("Manual trigger mode requires Arm before acquisition")
            return
        self._clear_runtime_axis_ranges()
        self._pending_measurement = None
        self._plot_update_scheduled = False
        self._stop_requested_for_current_run = False
        device_name = self.device_combo.currentData()
        target_average_count = (
            session.acquisition.averaging.count
            if average_run and session.acquisition.averaging.mode in {"linear", "peak"}
            else None
        )
        self._first_hit_locked_channel = None
        self._first_hit_axis_overrides = set()
        display_interval = self._acquisition_display_interval_seconds(session)
        self._acquisition_run_id = getattr(self, "_acquisition_run_id", 0) + 1
        worker = AcquisitionWorker(
            self.controller,
            device_name,
            average_run=average_run,
            target_average_count=target_average_count,
            display_interval_seconds=display_interval,
            run_id=self._acquisition_run_id,
        )
        stop_event = self._worker_stop_event(worker)
        thread = QtCore.QThread(self)
        worker.moveToThread(thread)
        thread.started.connect(worker.run)
        worker.started.connect(self._acquisition_started)
        worker.measurement_ready.connect(self._handle_worker_measurement)
        if hasattr(worker, "settings_applied"):
            worker.settings_applied.connect(self._handle_first_hit_settings)
        if hasattr(worker, "capture_level_applied"):
            worker.capture_level_applied.connect(self._handle_first_hit_capture_level)
        worker.status_changed.connect(self._handle_acquisition_status)
        worker.error.connect(self._handle_worker_error)
        worker.finished.connect(self._acquisition_worker_finished)
        worker.finished.connect(thread.quit, QtCore.Qt.DirectConnection)
        worker.finished.connect(worker.deleteLater)
        thread.finished.connect(self._acquisition_thread_finished)
        thread.finished.connect(thread.deleteLater)
        self._acquisition_worker = worker
        self._acquisition_thread = thread
        self._acquisition_stop_event = stop_event
        self._sync_usb_mode_editability()
        self.start_button.setEnabled(False)
        self.avg_button.setEnabled(False)
        self.record_button.setEnabled(False)
        self.stop_button.setEnabled(True)
        self.backend_combo.setEnabled(False)
        self.device_combo.setEnabled(False)
        self.refresh_devices_button.setEnabled(False)
        if average_run:
            self._update_average_progress(0, target_average_count or 0, state="等待采集")
        else:
            self.average_progress.hide()
        self.run_info_label.setText("State: starting avg" if average_run else "State: starting")
        self.device_info_label.setText(f"Device: {device_name}")
        self.statusBar().showMessage("Starting averaged acquisition" if average_run else "Starting acquisition")
        thread.start()

    @QtCore.Slot(int, float)
    def _handle_first_hit_capture_level(self, run_id: int, level: float) -> None:
        if (run_id != getattr(self, "_acquisition_run_id", None)
                or getattr(self, "_first_hit_settings_run_id", None) == run_id
                or getattr(self, "_first_hit_capture_run_id", None) == run_id
                or self._stop_requested_for_current_run):
            return
        self._first_hit_capture_run_id = run_id
        with QtCore.QSignalBlocker(self.trigger_level_edit):
            self.trigger_level_edit.setValue(level)
        self._set_trigger_percent_from_level(level, exact=True)
        self.trigger_level_edit.setToolTip(
            "首锤捕获使用模态设置中的独立电压；首锤后自动切换为峰值的35%。"
        )

    @QtCore.Slot(int, object)
    def _handle_first_hit_settings(self, run_id: int, settings: dict) -> None:
        if run_id != getattr(self, "_acquisition_run_id", None) or settings.get("state") != "applied":
            return
        if getattr(self, "_first_hit_settings_run_id", None) == run_id:
            return
        self._first_hit_settings_run_id = run_id
        channel_name = settings["channel"]
        self._first_hit_locked_channel = channel_name
        self._first_hit_axis_overrides = set()
        session = self.controller.state.session
        for channel in session.ai_channels:
            if channel.name == channel_name:
                channel.full_scale = settings["full_scale_v"]
                channel.min_value = -channel.full_scale
                channel.max_value = channel.full_scale
        session.acquisition.trigger.level = settings["trigger_level_v"]
        session.acquisition.trigger.level_percent = settings["trigger_level_v"] / settings["full_scale_v"] * 100
        for row in range(self.channel_table.rowCount()):
            if self.channel_table.item(row, 1).text() == channel_name:
                if channel_name not in self._pending_display_range_channels:
                    with QtCore.QSignalBlocker(self.channel_table):
                        self.channel_table.item(row, 9).setText(f"{settings['full_scale_v']:.12g}")
                self._sync_channel_grid()
                if self.channel_list.currentRow() == row:
                    self._load_channel_editor_from_row(row)
                break
        with QtCore.QSignalBlocker(self.trigger_level_edit):
            self.trigger_level_edit.setValue(settings["trigger_level_v"])
        self._set_trigger_percent_from_level(settings["trigger_level_v"], exact=True)
        self._refresh_full_scale_axis_ranges_for_channels([channel_name], force_auto_y=True, automatic=True)
        self.statusBar().showMessage(
            f"首锤已锁定：{channel_name} ±{settings['full_scale_v']:.6g} V，Abs Level {settings['trigger_level_v']:.6g} V"
        )

    @QtCore.Slot(str)
    def _handle_acquisition_status(self, message: str) -> None:
        if self._stop_requested_for_current_run:
            return
        self.run_info_label.setText(message)
        if message.startswith(("等待首锤", "等待触发")):
            self.statusBar().showMessage(message)
            if message.startswith("等待触发"):
                self._set_average_progress_state("等待触发")

    def _update_average_progress(self, count: int, target: int, *, state: str = "") -> None:
        self._average_progress_count = max(0, int(count or 0))
        self._average_progress_target = max(0, int(target or 0))
        self.average_progress.setRange(0, max(1, self._average_progress_target, self._average_progress_count))
        self.average_progress.setValue(self._average_progress_count)
        text = f"平均  {self._average_progress_count}"
        text += f" / {self._average_progress_target}" if self._average_progress_target else " 次"
        if state:
            text += f"  （{state}）"
        self.average_progress.setFormat(text)
        self.average_progress.setAccessibleName(text)
        self.average_progress.show()
        self._position_average_progress()

    def _set_average_progress_state(self, state: str) -> None:
        if not self.average_progress.isHidden():
            self._update_average_progress(
                self._average_progress_count, self._average_progress_target, state=state,
            )

    @staticmethod
    def _acquisition_display_interval_seconds(session: SessionConfig) -> float:
        sample_rate = max(float(session.acquisition.sample_rate), 1.0)
        frame_size = max(int(session.acquisition.frame_size), 1)
        frame_duration = frame_size / sample_rate
        return float(np.clip(frame_duration, 0.25, 1.0))

    @staticmethod
    def _worker_stop_event(worker: object) -> threading.Event:
        stop_event = getattr(worker, "stop_event", None)
        if isinstance(stop_event, threading.Event):
            return stop_event
        return threading.Event()

    def _stop_acquisition(self) -> None:
        append_log("stop acquisition: requested")
        pending = self._pending_acquisition_request
        self._pending_acquisition_request = None
        if self._recording_worker is not None:
            self.stop_button.setEnabled(False)
            self.avg_button.setEnabled(False)
            self.record_button.setEnabled(False)
            self.run_info_label.setText("State: stopping record")
            self.statusBar().showMessage("Stopping continuous recording")
            if self._recording_stop_event is not None:
                self._recording_stop_event.set()
            return
        if self._acquisition_worker is None:
            self.start_button.setEnabled(True)
            self.avg_button.setEnabled(True)
            self.record_button.setEnabled(True)
            self.stop_button.setEnabled(False)
            if pending is not None:
                self.backend_combo.setEnabled(True)
                self.device_combo.setEnabled(True)
                self.refresh_devices_button.setEnabled(self._device_refresh_thread is None)
                self._apply_netdaq_limits()
                self.statusBar().showMessage("已取消等待设备配置，不会自动开始采集")
            if self.run_info_label.text() not in {"State: idle", "State: error"}:
                self.run_info_label.setText("State: stopped")
            return
        self.stop_button.setEnabled(False)
        self.avg_button.setEnabled(False)
        self.record_button.setEnabled(False)
        self._pending_measurement = None
        self._stop_requested_for_current_run = True
        self._set_average_progress_state("停止中")
        self.run_info_label.setText("State: stopping")
        self.statusBar().showMessage("Stopping acquisition")
        if self._acquisition_stop_event is not None:
            self._acquisition_stop_event.set()

    @QtCore.Slot(object)
    def _acquisition_started(self, device_name: str | None) -> None:
        self._set_device_connected(True)
        self.device_info_label.setText(f"Device: {device_name}")
        if self.controller.backend.__class__.__name__ == "NetDaqBackend":
            self.device_info_label.setText(f"NetDAQ (experimental) | Fs={self.session.acquisition.sample_rate:.9g} Hz")
        self.run_info_label.setText("State: running")
        self.statusBar().showMessage("Acquisition running")

    @QtCore.Slot(object)
    def _recording_started(self, device_name: str | None) -> None:
        self.device_info_label.setText(f"Device: {device_name}")
        if self.controller.backend.__class__.__name__ == "NetDaqBackend":
            self.device_info_label.setText(f"NetDAQ (experimental) | Fs={self.session.acquisition.sample_rate:.9g} Hz")
        self.run_info_label.setText("State: recording")
        if self._recording_output_dir is not None:
            self.statusBar().showMessage(f"Recording to {self._recording_output_dir}")
        else:
            self.statusBar().showMessage("Recording")

    @QtCore.Slot(object)
    def _handle_worker_measurement(self, measurement) -> None:
        self._set_device_connected(True)
        if self._stop_requested_for_current_run:
            return
        if measurement.metadata.get("averaging_enabled", False):
            state = "采集中"
            if measurement.metadata.get("rejected", False):
                state = "本帧剔除"
            elif measurement.metadata.get("smart_hit_state") == "pending":
                state = "暂存"
            self._update_average_progress(
                measurement.metadata.get("average_count", 0),
                measurement.metadata.get("average_target", 0),
                state=state,
            )
        else:
            self.average_progress.hide()
        if "manual" in self._current_combo_value(self.trigger_mode_combo).strip().lower() and self.trigger_enable.isChecked():
            self.trigger_enable.setChecked(False)
            self._sync_trigger_arm_button()
        self._pending_measurement = measurement
        if self._plot_update_scheduled:
            return
        self._plot_update_scheduled = True
        QtCore.QTimer.singleShot(0, self._flush_pending_measurement)

    def _flush_pending_measurement(self) -> None:
        measurement = self._pending_measurement
        self._pending_measurement = None
        self._plot_update_scheduled = False
        if measurement is None:
            return
        if self._stop_requested_for_current_run:
            return
        self._plot_measurement(measurement)
        average_count = measurement.metadata.get("average_count", 0)
        average_target = measurement.metadata.get("average_target", 0)
        averaging_enabled = measurement.metadata.get("averaging_enabled", False)
        average_suffix = (
            f" | avg:{average_count}/{average_target}"
            if averaging_enabled and average_target
            else f" | avg:{average_count}"
            if averaging_enabled
            else ""
        )
        frame_label = (
            f"avg frame {max(1, int(average_count or 0))}"
            if averaging_enabled and average_count
            else f"frame {measurement.metadata.get('frame_index', '?')}"
        )
        double_hit_suffix = ""
        if measurement.metadata.get("double_hit_reference_channel"):
            double_hit_suffix = (
                f" | ref={measurement.metadata.get('double_hit_reference_channel')}"
                f" peaks={measurement.metadata.get('double_hit_peak_count', 0)}"
            )
        self.run_info_label.setText(
            f"State: {frame_label}"
            f"{average_suffix}"
            f" | dblhit={measurement.metadata.get('double_hit_rejected', False)}"
            f" | ovld={measurement.metadata.get('overload_rejected', False)}"
            f"{double_hit_suffix}"
        )
        if measurement.metadata.get("smart_hit_active", False):
            status = self._smart_hit_status(measurement)
            self.run_info_label.setText(
                f"智能选锤 {average_count}/{average_target} | {measurement.metadata.get('smart_hit_reason', '')}"
                f" {measurement.metadata.get('smart_hit_channel', '')}"
            )
            self.run_info_label.setToolTip(status)
        elif measurement.metadata.get("rejected", False):
            reasons = []
            if measurement.metadata.get("double_hit_rejected", False):
                reasons.append("double hit")
            if measurement.metadata.get("overload_rejected", False):
                reasons.append("overload")
            reason_text = ", ".join(reasons) if reasons else "reject"
            status = f"Rejected frame {measurement.metadata.get('frame_index', '?')} ({reason_text})"
            if measurement.metadata.get("double_hit_reference_channel"):
                status += (
                    f" | ref={measurement.metadata.get('double_hit_reference_channel')}"
                    f" peaks={measurement.metadata.get('double_hit_peak_count', 0)}"
                )
            if averaging_enabled and average_target:
                status += f" | avg {int(average_count)}/{int(average_target)}"
        elif averaging_enabled and average_count:
            status = f"Avg frame {int(average_count)}"
            if average_target:
                status += f"/{int(average_target)}"
            status += " acquired"
        else:
            status = f"Frame {measurement.metadata.get('frame_index', '?')} acquired"
        self.statusBar().showMessage(status)

    @staticmethod
    def _smart_hit_status(measurement) -> str:
        info = measurement.metadata
        state = {"pending": "暂存", "accepted": "接受", "rejected": "剔除"}.get(info.get("smart_hit_state"), "")
        text = (f"已接受 {info.get('average_count', 0)}/{info.get('average_target', 0)}"
                f"，已尝试 {info.get('smart_hit_attempted', 0)}，最近一锤：{state} {info.get('smart_hit_reason', '')}"
                f"，力峰值 {info.get('smart_hit_force_peak', 0):.3g} {info.get('smart_hit_force_unit', '')}")
        if info.get("smart_hit_deviation") is not None:
            text += f"，{info.get('smart_hit_channel', '')} 偏差 {info['smart_hit_deviation']:.1%}"
        if info.get("smart_hit_warnings"):
            text += "；" + "；".join(info["smart_hit_warnings"])
        for overload in info.get("overload_details", []):
            if overload["kind"] == "software":
                text += (f"；{overload['channel']} 峰值 {overload['peak_v']:.6g} V"
                         f" 达到设置量程限制 ±{overload['limit_v']:.6g} V")
                if overload["channel"] != info.get("double_hit_reference_channel"):
                    text += "（响应通道需单独调大量程）"
            else:
                text += f"；{overload['channel']} 硬件过载，请减小敲击力度或检查传感器"
        if info.get("smart_hit_consecutive_rejections", 0) >= 10:
            text = "【连续10锤以上未合格，请检查敲击及参数】" + text
        return text

    @QtCore.Slot(object)
    def _handle_recording_preview(self, measurement) -> None:
        self._plot_measurement_view(
            self.top_plot,
            measurement,
            "time",
            self._value_mode(self.top_value_mode_combo),
        )
        self._plot_measurement_view(
            self.bottom_plot,
            measurement,
            "time",
            self._value_mode(self.bottom_value_mode_combo),
        )

    @QtCore.Slot(object)
    def _handle_recording_status(self, status: RecordingStatus) -> None:
        self._set_device_connected(True)
        elapsed = int(status.elapsed_seconds)
        hours, remainder = divmod(elapsed, 3600)
        minutes, seconds = divmod(remainder, 60)
        text = (
            f"Recording: {hours:02d}:{minutes:02d}:{seconds:02d} stored"
            f" | segment {status.segment_index}"
            f" | samples {status.total_samples}"
        )
        self.run_info_label.setText(text)
        self.statusBar().showMessage(text)

    @QtCore.Slot(str)
    def _handle_worker_error(self, message: str) -> None:
        self._set_device_connected(False)
        idle = self._acquisition_thread is None and self._recording_thread is None
        self.start_button.setEnabled(idle)
        self.avg_button.setEnabled(idle)
        self.record_button.setEnabled(idle)
        self.stop_button.setEnabled(False)
        self.backend_combo.setEnabled(idle)
        self.device_combo.setEnabled(idle)
        self.refresh_devices_button.setEnabled(idle)
        self.run_info_label.setText("State: error")
        self._set_average_progress_state("采集失败")
        self._apply_netdaq_limits()
        self.statusBar().showMessage(f"Acquisition error: {message}")
        QtWidgets.QMessageBox.critical(self, "Acquisition Failed", message)

    @QtCore.Slot()
    def _acquisition_worker_finished(self) -> None:
        if self.run_info_label.text() != "State: error":
            self.run_info_label.setText("State: finalizing")

    def _commit_pending_display_ranges(self) -> None:
        if not self._pending_display_range_channels or not self._can_save_session():
            return
        changed = self._pending_display_range_channels
        self._pending_display_range_channels = set()
        row = self._trigger_channel_index()
        if (0 <= row < self.channel_table.rowCount()
                and self.channel_table.item(row, 1).text() in changed):
            self._trigger_level_percent_changed(self.trigger_level_percent_combo.currentText())
        self._read_session_from_widgets()

    @QtCore.Slot()
    def _acquisition_thread_finished(self) -> None:
        append_log("acquisition thread: finished")
        self._acquisition_worker = None
        self._acquisition_thread = None
        self._acquisition_stop_event = None
        self._commit_pending_display_ranges()
        self.start_button.setEnabled(True)
        self.avg_button.setEnabled(True)
        self.record_button.setEnabled(True)
        self.stop_button.setEnabled(False)
        self.backend_combo.setEnabled(True)
        self.device_combo.setEnabled(True)
        self.refresh_devices_button.setEnabled(True)
        self._apply_netdaq_limits()
        if self.run_info_label.text() not in {"State: error"}:
            complete = (self._average_progress_target > 0
                        and self._average_progress_count >= self._average_progress_target)
            self._set_average_progress_state(
                "完成" if complete else "未完成" if self._average_progress_target else "已停止",
            )
            self.run_info_label.setText("State: stopped")
            self.statusBar().showMessage("Acquisition stopped")
            measurement = self.controller.state.measurement
            if measurement is not None and measurement.metadata.get("smart_hit_active"):
                incomplete = measurement.metadata.get("smart_hit_incomplete", True)
                self.run_info_label.setText("智能选锤：未完成" if incomplete else "智能选锤：完成")
                self.statusBar().showMessage(self.run_info_label.text() + " | " + self._smart_hit_status(measurement))

    @QtCore.Slot()
    def _recording_worker_finished(self) -> None:
        if self.run_info_label.text() != "State: error":
            self.run_info_label.setText("State: finalizing record")

    @QtCore.Slot()
    def _recording_thread_finished(self) -> None:
        append_log("recording thread: finished")
        output_dir = self._recording_output_dir
        self._recording_worker = None
        self._recording_thread = None
        self._recording_stop_event = None
        self._commit_pending_display_ranges()
        self.start_button.setEnabled(True)
        self.avg_button.setEnabled(True)
        self.record_button.setEnabled(True)
        self.stop_button.setEnabled(False)
        self.backend_combo.setEnabled(True)
        self.device_combo.setEnabled(True)
        self.refresh_devices_button.setEnabled(True)
        self._apply_netdaq_limits()
        if self.run_info_label.text() not in {"State: error"}:
            self.run_info_label.setText("State: stopped")
            if output_dir is not None:
                self.statusBar().showMessage(f"Continuous recording saved to {output_dir}")
            else:
                self.statusBar().showMessage("Continuous recording stopped")

    def _plot_measurement(self, measurement) -> None:
        self._plot_measurement_view(
            self.top_plot,
            measurement,
            self._effective_display_mode_for_key("top"),
            self._analysis_value_mode_for_key("top"),
        )
        self._plot_measurement_view(
            self.bottom_plot,
            measurement,
            self._effective_display_mode_for_key("bottom"),
            self._analysis_value_mode_for_key("bottom"),
        )
        self._update_plot_layout(self.layout_mode_combo.currentText())
        self._update_axis_labels()
        self._apply_axis_scale(
            "top",
            y_scope=self._axis_y_scope_for_plot("top"),
        )
        self._apply_axis_scale(
            "bottom",
            y_scope=self._axis_y_scope_for_plot("bottom"),
        )
        self._refresh_cursor_for_current_curve("top")
        self._refresh_cursor_for_current_curve("bottom")
        self._refresh_markers("top")
        self._refresh_markers("bottom")
        self._update_marker_readout("top")
        self._update_marker_readout("bottom")

    def _axis_y_scope_for_plot(self, key: str) -> str:
        reference = getattr(self, "_first_hit_locked_channel", None)
        if (reference is not None and self._effective_display_mode_for_key(key) == "time"
                and key not in getattr(self, "_first_hit_axis_overrides", set())
                and self._manual_y_ranges.get(key) is None
                and any(reference in self._trace_aliases(name) for name in self._last_plot_cache.get(key, {}))):
            self._channel_full_scale_focus[key] = reference
            self._auto_y_follow_visible_x[key] = False
            return "channel_full_scale"
        if self._channel_full_scale_focus.get(key) is not None:
            return "channel_full_scale"
        if self._auto_y_follow_visible_x.get(key, False):
            return "visible"
        if self._effective_display_mode_for_key(key) == "time":
            return "channel_full_scale"
        return "legacy"

    @staticmethod
    def _value_mode_options(display_mode: str) -> list[str]:
        return [value for _label, value in MainWindow.VALUE_MODE_ITEMS.get(display_mode, [("raw", "raw")])]

    @staticmethod
    def _value_mode_labels(display_mode: str) -> list[tuple[str, str]]:
        return MainWindow.VALUE_MODE_ITEMS.get(display_mode, [("raw", "raw")])

    def _sync_value_mode_options(self, combo: QtWidgets.QComboBox, display_mode: str) -> None:
        current = self._value_mode(combo)
        options = self._value_mode_labels(display_mode)
        combo.blockSignals(True)
        combo.clear()
        for label, value in options:
            combo.addItem(label, value)
        option_values = [value for _label, value in options]
        if current in option_values:
            combo.setCurrentIndex(option_values.index(current))
        else:
            combo.setCurrentIndex(0)
        combo.blockSignals(False)
        if combo is self.top_value_mode_combo:
            self._set_combo_items(
                self.top_value_strip_combo,
                [label for label, _value in options],
                combo.currentText(),
            )
        elif combo is self.bottom_value_mode_combo:
            self._set_combo_items(
                self.bottom_value_strip_combo,
                [label for label, _value in options],
                combo.currentText(),
            )

    def _advanced_mode_for_key(self, key: str) -> str:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        if display_mode == "advanced":
            advanced_mode = self._value_mode(self._value_combo_for_key(key))
            if advanced_mode in self._value_mode_options("advanced"):
                return advanced_mode
        return display_mode

    def _analysis_value_mode_for_key(self, key: str) -> str:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        value_mode = self._value_mode(self._value_combo_for_key(key))
        if display_mode == "advanced":
            advanced_mode = value_mode
            advanced_options = self._value_mode_options(advanced_mode)
            return advanced_options[0] if advanced_options else "real"
        return value_mode

    def _sync_advanced_value_mode_for_key(self, key: str) -> None:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        if display_mode in self._value_mode_options("advanced"):
            value_combo = self._value_combo_for_key(key)
            current_value = self._value_mode(value_combo)
            options = self._value_mode_options(display_mode)
            if current_value not in options and options:
                self._set_combo_data_silent(value_combo, options[0])
                self._sync_value_strip_from_combo(value_combo)

    @staticmethod
    def _set_combo_items(combo: QtWidgets.QComboBox, items: list[str], current: str | None = None) -> None:
        combo.blockSignals(True)
        combo.clear()
        combo.addItems(items)
        if current and current in items:
            combo.setCurrentText(current)
        elif items:
            combo.setCurrentIndex(0)
        combo.blockSignals(False)

    @staticmethod
    def _sync_value_combo_from_strip(combo: QtWidgets.QComboBox, text: str) -> None:
        for index in range(combo.count()):
            if combo.itemText(index) == text:
                combo.setCurrentIndex(index)
                return

    @staticmethod
    def _default_value_mode_for_display(display_mode: str) -> str | None:
        defaults = {
            "time": "real",
            "autospectrum": "log_power_per_hz",
            "frf": "dB",
        }
        return defaults.get(display_mode)

    def _apply_default_value_mode(self, key: str) -> None:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        default_value_mode = self._default_value_mode_for_display(display_mode)
        value_combo = self._value_combo_for_key(key)
        if default_value_mode in self._value_mode_options(display_mode):
            self._set_combo_data_silent(value_combo, default_value_mode)
            self._sync_value_strip_from_combo(value_combo)
        elif display_mode == "advanced" and value_combo.count():
            self._sync_value_strip_from_combo(value_combo)

    def _display_combo_for_key(self, key: str) -> QtWidgets.QComboBox:
        return self.top_display_combo if key == "top" else self.bottom_display_combo

    def _value_combo_for_key(self, key: str) -> QtWidgets.QComboBox:
        return self.top_value_mode_combo if key == "top" else self.bottom_value_mode_combo

    def _display_strip_combo_for_key(self, key: str) -> QtWidgets.QComboBox:
        return self.top_display_strip_combo if key == "top" else self.bottom_display_strip_combo

    def _value_strip_combo_for_key(self, key: str) -> QtWidgets.QComboBox:
        return self.top_value_strip_combo if key == "top" else self.bottom_value_strip_combo

    def _yscale_combo_for_key(self, key: str) -> QtWidgets.QComboBox:
        return self.top_yscale_combo if key == "top" else self.bottom_yscale_combo

    def _set_active_plot_key(self, key: str) -> None:
        if key in {"top", "bottom"}:
            self._active_plot_key = key

    def _set_active_plot_display_mode(self, mode: str, key: str | None = None) -> None:
        target_key = key or getattr(self, "_active_plot_key", "top")
        if target_key not in {"top", "bottom"}:
            target_key = "top"
        display_combo = self._display_combo_for_key(target_key)
        if mode in self._value_mode_options("advanced"):
            self._set_display_mode_silent(display_combo, mode)
            value_options = self._value_mode_options(mode)
            if value_options:
                value_combo = self._value_combo_for_key(target_key)
                self._set_combo_data_silent(value_combo, value_options[0])
                self._sync_value_strip_from_combo(value_combo)
            self._display_mode_changed(target_key)
            self.statusBar().showMessage(
                f"{target_key.title()} display set to {self._display_label_for_mode(mode)}"
            )
            return
        self._set_display_mode_silent(display_combo, mode)
        self._display_mode_changed(target_key)

    @staticmethod
    def _default_xscale_for_display(display_mode: str) -> str:
        if display_mode in {
            "autospectrum",
            "cumulative_psd",
            "frf",
            "coherence",
            "cross_spectrum",
            "foundation_vibration",
            "dynamic_stiffness",
        }:
            return "log"
        return "linear"

    @staticmethod
    def _default_yscale_for_value(display_mode: str, value_mode: str) -> str:
        if display_mode == "advanced":
            display_mode = value_mode
            value_mode = MainWindow._value_mode_options(display_mode)[0]
        if display_mode in {"cumulative_psd", "foundation_vibration", "dynamic_stiffness"}:
            return "log"
        if display_mode == "autospectrum" and value_mode.startswith("log_"):
            return "log"
        if display_mode in {"frf", "cross_spectrum"} and value_mode == "log_mag":
            return "log"
        return "linear"

    def _reset_plot_display_state(self) -> None:
        self._first_hit_locked_channel = None
        self._first_hit_axis_overrides = set()
        for key in ("top", "bottom"):
            self._manual_x_ranges[key] = None
            self._manual_y_ranges[key] = None
            self._channel_full_scale_focus[key] = None
            self._auto_y_follow_visible_x[key] = True
            self._preferred_trace_checks[key] = None
            self._active_trace_names[key] = None
            self._trace_checks_user_modified[key] = False
        for combo in (
            self.top_xscale_combo,
            self.bottom_xscale_combo,
            self.top_yscale_combo,
            self.bottom_yscale_combo,
        ):
            self._set_combo_text_silent(combo, "linear")

    def _set_combo_text_silent(self, combo: QtWidgets.QComboBox, text: str) -> None:
        if combo.currentText() == text:
            return
        combo.blockSignals(True)
        combo.setCurrentText(text)
        combo.blockSignals(False)

    def _set_combo_data_silent(self, combo: QtWidgets.QComboBox, value: str) -> None:
        if self._value_mode(combo) == value:
            return
        for index in range(combo.count()):
            if combo.itemData(index) == value:
                combo.blockSignals(True)
                combo.setCurrentIndex(index)
                combo.blockSignals(False)
                return

    @classmethod
    def _advanced_display_modes(cls) -> set[str]:
        return {value for _label, value in cls.ADVANCED_DISPLAY_MODE_ITEMS}

    def _ensure_display_mode_item(self, combo: QtWidgets.QComboBox, mode: str) -> None:
        if combo.findData(mode) >= 0:
            return
        combo.addItem(self._display_label_for_mode(mode), mode)

    def _remove_temporary_advanced_display_items(self, combo: QtWidgets.QComboBox) -> None:
        advanced_modes = self._advanced_display_modes()
        combo.blockSignals(True)
        try:
            for index in range(combo.count() - 1, -1, -1):
                if str(combo.itemData(index)) in advanced_modes:
                    combo.removeItem(index)
        finally:
            combo.blockSignals(False)

    def _sync_display_strip_from_combo(self, combo: QtWidgets.QComboBox) -> None:
        if not hasattr(self, "top_display_strip_combo"):
            return
        mode = self._display_mode(combo)
        if combo is self.top_display_combo:
            target = self.top_display_strip_combo
        elif combo is self.bottom_display_combo:
            target = self.bottom_display_strip_combo
        else:
            return
        if mode in self._advanced_display_modes():
            target.blockSignals(True)
            try:
                self._ensure_display_mode_item(target, mode)
                index = target.findData(mode)
                if index >= 0:
                    target.setCurrentIndex(index)
            finally:
                target.blockSignals(False)
        else:
            self._remove_temporary_advanced_display_items(target)
            self._set_combo_text_silent(target, combo.currentText())

    def _set_display_mode_silent(self, combo: QtWidgets.QComboBox, mode: str) -> None:
        if mode in self._value_mode_options("advanced"):
            if self._display_mode(combo) != mode:
                combo.blockSignals(True)
                try:
                    self._ensure_display_mode_item(combo, mode)
                    index = combo.findData(mode)
                    if index >= 0:
                        combo.setCurrentIndex(index)
                finally:
                    combo.blockSignals(False)
            self._sync_display_strip_from_combo(combo)
            value_combo = (
                self.top_value_mode_combo
                if combo is self.top_display_combo
                else self.bottom_value_mode_combo
            )
            self._sync_value_mode_options(value_combo, mode)
            self._sync_value_strip_from_combo(value_combo)
            return
        if self._display_mode(combo) == mode:
            self._sync_display_strip_from_combo(combo)
            return
        self._remove_temporary_advanced_display_items(combo)
        for index in range(combo.count()):
            if combo.itemData(index) == mode:
                combo.blockSignals(True)
                combo.setCurrentIndex(index)
                combo.blockSignals(False)
                self._sync_display_strip_from_combo(combo)
                return
        self._set_combo_text_silent(combo, self._display_label_for_mode(mode))
        self._sync_display_strip_from_combo(combo)

    def _sync_value_strip_from_combo(self, combo: QtWidgets.QComboBox) -> None:
        if combo is self.top_value_mode_combo:
            self._set_combo_items(
                self.top_value_strip_combo,
                [combo.itemText(index) for index in range(combo.count())],
                combo.currentText(),
            )
        elif combo is self.bottom_value_mode_combo:
            self._set_combo_items(
                self.bottom_value_strip_combo,
                [combo.itemText(index) for index in range(combo.count())],
                combo.currentText(),
            )

    def _apply_default_axis_modes(self, key: str) -> None:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        value_mode = self._value_mode(self._value_combo_for_key(key))
        effective_display = self._advanced_mode_for_key(key)
        effective_value = self._analysis_value_mode_for_key(key)
        self._set_combo_text_silent(
            self._xscale_combo_for_key(key), self._default_xscale_for_display(effective_display)
        )
        self._set_combo_text_silent(
            self._yscale_combo_for_key(key), self._default_yscale_for_value(effective_display, effective_value)
        )

    def _display_mode_changed(self, key: str) -> None:
        self._set_active_plot_key(key)
        display_mode = self._display_mode(self._display_combo_for_key(key))
        if display_mode not in self._advanced_display_modes():
            self._remove_temporary_advanced_display_items(self._display_combo_for_key(key))
            self._remove_temporary_advanced_display_items(self._display_strip_combo_for_key(key))
        self._manual_x_ranges[key] = None
        self._manual_y_ranges[key] = None
        self._channel_full_scale_focus[key] = None
        self._auto_y_follow_visible_x[key] = True
        self._preferred_trace_checks[key] = None
        self._trace_checks_user_modified[key] = False
        self._sync_advanced_value_mode_for_key(key)
        self._apply_default_value_mode(key)
        self._apply_default_axis_modes(key)
        self._refresh_trace_lists_from_available_sources()
        self._refresh_current_measurement_view()

    def _value_mode_changed(self, key: str) -> None:
        self._set_active_plot_key(key)
        if self._display_mode(self._display_combo_for_key(key)) == "advanced":
            self._manual_x_ranges[key] = None
            self._manual_y_ranges[key] = None
            self._channel_full_scale_focus[key] = None
            self._auto_y_follow_visible_x[key] = True
            self._apply_default_axis_modes(key)
            self._refresh_trace_lists_from_available_sources()
            self._refresh_current_measurement_view()
            return
        self._manual_y_ranges[key] = None
        self._channel_full_scale_focus[key] = None
        self._auto_y_follow_visible_x[key] = True
        display_mode = self._effective_display_mode_for_key(key)
        value_mode = self._analysis_value_mode_for_key(key)
        self._set_combo_text_silent(
            self._yscale_combo_for_key(key), self._default_yscale_for_value(display_mode, value_mode)
        )
        self._refresh_current_measurement_view()

    def _apply_display_defaults_for_measurement(self, measurement) -> None:
        if measurement is None:
            self._refresh_trace_lists_from_available_sources()
            return
        if self._apply_legacy_display_state(measurement):
            return
        top_mode = "time"
        if not measurement.time_data.get("channels") and measurement.spectra.get("autospectrum"):
            top_mode = "autospectrum"
        bottom_mode = "frf"
        if not measurement.frf:
            if measurement.coherence:
                bottom_mode = "coherence"
            elif measurement.cross_spectra:
                bottom_mode = "cross_spectrum"
            elif measurement.spectra.get("autospectrum"):
                bottom_mode = "autospectrum"
            elif measurement.time_data.get("channels"):
                bottom_mode = "time"
        self.top_display_combo.setCurrentText(self._display_label_for_mode(top_mode))
        self.bottom_display_combo.setCurrentText(self._display_label_for_mode(bottom_mode))
        self._refresh_trace_lists_from_available_sources()

    def _apply_legacy_display_state(self, measurement) -> bool:
        state = getattr(measurement, "metadata", {}).get("legacy_display_state")
        if not isinstance(state, dict) or not state:
            return False
        layout = state.get("layout")
        if layout in {"dual", "single"} and hasattr(self, "layout_mode_combo"):
            self._set_combo_text_silent(self.layout_mode_combo, str(layout))
            self._update_plot_layout(str(layout))
        for key in ("top", "bottom"):
            panel_state = state.get(key)
            if not isinstance(panel_state, dict):
                continue
            display_mode = panel_state.get("mode")
            if isinstance(display_mode, str):
                display_combo = self._display_combo_for_key(key)
                value_combo = self._value_combo_for_key(key)
                self._set_display_mode_silent(display_combo, display_mode)
                current_display_mode = self._display_mode(display_combo)
                self._sync_value_mode_options(value_combo, current_display_mode)
            value_mode = panel_state.get("value_mode")
            if isinstance(value_mode, str) and value_mode in self._value_mode_options(
                self._effective_display_mode_for_key(key)
            ):
                self._set_combo_data_silent(self._value_combo_for_key(key), value_mode)
                self._sync_value_strip_from_combo(self._value_combo_for_key(key))
            current_display_mode = self._effective_display_mode_for_key(key)
            current_value_mode = self._analysis_value_mode_for_key(key)
            self._set_combo_text_silent(
                self._yscale_combo_for_key(key),
                self._default_yscale_for_value(current_display_mode, current_value_mode),
            )
            xscale = panel_state.get("xscale")
            if xscale in {"linear", "log"}:
                self._set_combo_text_silent(self._xscale_combo_for_key(key), str(xscale))
            axis_range = panel_state.get("axis_range")
            if isinstance(axis_range, dict):
                try:
                    xmin = float(axis_range["xmin"])
                    xmax = float(axis_range["xmax"])
                except (KeyError, TypeError, ValueError):
                    pass
                else:
                    if xmax > xmin and (xscale != "log" or xmin > 0.0):
                        self._manual_x_ranges[key] = (xmin, xmax)
                    self._manual_y_ranges[key] = None
                    self._channel_full_scale_focus[key] = None
                    self._auto_y_follow_visible_x[key] = True
            trace_names = panel_state.get("trace_names")
            if isinstance(trace_names, list):
                available_names = self._measurement_trace_names_for_display(
                    measurement, self._display_mode(self._display_combo_for_key(key))
                )
                if not available_names:
                    available_names = self._configured_trace_names_for_display(
                        self._display_mode(self._display_combo_for_key(key))
                    )
                resolved_trace_names = self._resolve_trace_names(
                    [str(name) for name in trace_names], available_names
                )
                if not resolved_trace_names:
                    resolved_trace_names = [str(name) for name in trace_names]
                self._preferred_trace_checks[key] = set(resolved_trace_names)
                if resolved_trace_names:
                    self._active_trace_names[key] = resolved_trace_names[0]
        self._refresh_trace_lists_from_available_sources()
        self._update_axis_labels()
        return True

    @classmethod
    def _display_label_for_mode(cls, mode: str) -> str:
        for label, value in cls.DISPLAY_MODE_ITEMS:
            if value == mode:
                return label
        for label, value in cls.ADVANCED_DISPLAY_MODE_ITEMS:
            if value == mode:
                return label
        return mode

    def _capture_current_legacy_display_state(self) -> dict[str, object]:
        state: dict[str, object] = {
            "layout": self.layout_mode_combo.currentText() if hasattr(self, "layout_mode_combo") else "dual"
        }
        for key in ("top", "bottom"):
            display_mode = self._effective_display_mode_for_key(key)
            value_mode = self._analysis_value_mode_for_key(key)
            available_names = self._available_trace_names_for_key(key)
            checked_names = self._checked_trace_names(key)
            trace_names = [name for name in available_names if name in checked_names]
            if not trace_names and available_names:
                trace_names = available_names
            panel_state: dict[str, object] = {
                "mode": display_mode,
                "value_mode": value_mode,
                "xscale": self._xscale_combo_for_key(key).currentText(),
                "trace_names": trace_names,
                "reference_channel": self._current_reference_name(),
            }
            existing_state = {}
            measurement = self.controller.state.measurement
            metadata = getattr(measurement, "metadata", {}) if measurement is not None else {}
            legacy_state = metadata.get("legacy_display_state", {}) if isinstance(metadata, dict) else {}
            if isinstance(legacy_state, dict) and isinstance(legacy_state.get(key), dict):
                existing_state = legacy_state[key]
            for field_name in (
                "legacy_yintfac_index",
                "legacy_yapcor_index",
                "legacy_xcref_index",
                "legacy_x_unit_index",
            ):
                panel_state[field_name] = existing_state.get(field_name, 1)
            state[key] = panel_state
        return state

    def _snapshot_with_current_display_state(self):
        snapshot = self.controller.snapshot()
        if snapshot.measurement is None:
            return snapshot
        filtered_measurement = filter_measurement_to_enabled_channels(
            snapshot.measurement,
            snapshot.config,
        )
        if filtered_measurement is None:
            return snapshot
        filtered_measurement.metadata = {
            **filtered_measurement.metadata,
            "legacy_display_state": self._capture_current_legacy_display_state(),
        }
        return SavedSession(
            config=snapshot.config,
            measurement=filtered_measurement,
            source_path=snapshot.source_path,
        )

    @staticmethod
    def _transform_curve(values: np.ndarray, value_mode: str) -> np.ndarray:
        return transform_curve(values, value_mode)

    @staticmethod
    def _legacy_frequency_int_vector(freqs: np.ndarray, yintfac_index: int) -> np.ndarray:
        return legacy_frequency_int_vector(freqs, yintfac_index)

    @staticmethod
    def _legacy_j_factor(yintfac_index: int) -> complex:
        return legacy_j_factor(yintfac_index)

    @staticmethod
    def _align_vector_to_values(vector: np.ndarray | float, values: np.ndarray) -> np.ndarray | float:
        return align_vector_to_values(vector, values)

    @staticmethod
    def _transform_autospectrum(values: np.ndarray, value_mode: str, rbw_hz: float = 1.0) -> np.ndarray:
        return transform_autospectrum(values, value_mode, rbw_hz)

    @staticmethod
    def _transform_legacy_autospectrum(
        values: np.ndarray,
        value_mode: str,
        rbw_hz: float,
        euscale_fac: float = 1.0,
        db_ref: float = 1.0,
        units_value: float = 1.0,
        wincor: float = 1.0,
        yapcor_index: int = 1,
        int_vec: np.ndarray | float = 1.0,
    ) -> np.ndarray:
        return transform_legacy_autospectrum(
            values,
            value_mode,
            rbw_hz,
            euscale_fac=euscale_fac,
            db_ref=db_ref,
            units_value=units_value,
            wincor=wincor,
            yapcor_index=yapcor_index,
            int_vec=int_vec,
        )

    @staticmethod
    def _measurement_rbw(measurement) -> float:
        metadata = getattr(measurement, "metadata", {})
        try:
            rbw_hz = float(metadata.get("rbw_hz", 0.0))
        except (TypeError, ValueError, AttributeError):
            rbw_hz = 0.0
        if rbw_hz > 0.0:
            return rbw_hz
        freqs = np.asarray(measurement.spectra.get("f", []), dtype=float)
        if freqs.size > 1:
            return max(float(freqs[1] - freqs[0]), 1e-20)
        return 1.0

    @staticmethod
    def _trace_response_name(trace_name: str) -> str:
        return trace_name.split("->")[-1].strip()

    @staticmethod
    def _trace_reference_name(trace_name: str, default: str = "ai0") -> str:
        if "->" in trace_name:
            return trace_name.split("->", 1)[0].strip()
        return default

    @staticmethod
    def _effective_euscale_fac(sensitivity: float, per_eu_mode: str | None = "/Volt") -> float:
        normalized = (per_eu_mode or "/Volt").strip().lower()
        if normalized in {"", "off", "none"}:
            return 1.0
        per_voltage_factor = {
            "/volt": 1.0,
            "/v": 1.0,
            "/mv": 1_000.0,
            "/millivolt": 1_000.0,
            "/uv": 1_000_000.0,
            "/microvolt": 1_000_000.0,
            "/kv": 0.001,
            "/kilovolt": 0.001,
        }.get(normalized, 1.0)
        return float(sensitivity) * per_voltage_factor

    def _legacy_channel_display_params(self, measurement, trace_name: str) -> dict[str, float | str]:
        metadata = getattr(measurement, "metadata", {})
        legacy_channels = metadata.get("legacy_channels", {})
        if isinstance(legacy_channels, dict):
            if trace_name in legacy_channels:
                return dict(legacy_channels[trace_name])
            for params in legacy_channels.values():
                if not isinstance(params, dict):
                    continue
                if params.get("label") == trace_name or params.get("name") == trace_name:
                    return dict(params)
        for channel in getattr(self.session, "ai_channels", []):
            if channel.name == trace_name or channel.label == trace_name:
                return {
                    "name": channel.name,
                    "label": channel.label,
                    "euscale_fac": self._effective_euscale_fac(
                        channel.sensitivity, channel.per_eu_mode
                    ),
                    "db_ref": float(channel.db_reference),
                    "fs_val": float(channel.full_scale),
                    "eu_string": channel.engineering_unit,
                    "per_eu_mode": channel.per_eu_mode,
                }
        return {
            "name": trace_name,
            "label": trace_name,
            "euscale_fac": 1.0,
            "db_ref": 1.0,
            "fs_val": 1.0,
            "eu_string": "",
        }

    def _channel_display_params(self, measurement, trace_name: str) -> dict[str, float | str]:
        return self._legacy_channel_display_params(measurement, trace_name)

    def _transform_time_for_trace(
        self,
        measurement,
        trace_name: str,
        values: np.ndarray,
        value_mode: str,
    ) -> np.ndarray:
        channel_params = self._channel_display_params(measurement, trace_name)
        scale = float(channel_params.get("euscale_fac", 1.0))
        scaled = np.asarray(values) * scale
        return self._transform_curve(scaled, value_mode)

    def _legacy_panel_state(self, measurement, key: str) -> dict:
        metadata = getattr(measurement, "metadata", {})
        state = metadata.get("legacy_display_state", {})
        panel_state = state.get(key, {}) if isinstance(state, dict) else {}
        return panel_state if isinstance(panel_state, dict) else {}

    @staticmethod
    def _uses_legacy_display_scaling(measurement) -> bool:
        metadata = getattr(measurement, "metadata", {})
        return bool(
            isinstance(metadata, dict)
            and (metadata.get("source") == "legacy_vna" or metadata.get("legacy_channels"))
        )

    def _legacy_panel_int_vec(self, measurement, key: str) -> np.ndarray:
        freqs = np.asarray(measurement.spectra.get("f", []), dtype=float)
        if freqs.size == 0:
            return np.array([], dtype=float)
        panel_state = self._legacy_panel_state(measurement, key)
        yintfac_index = int(panel_state.get("legacy_yintfac_index", 1))
        return self._legacy_frequency_int_vector(freqs, yintfac_index)

    def _panel_int_vec(self, measurement, key: str) -> np.ndarray:
        return self._legacy_panel_int_vec(measurement, key)

    def _panel_yapcor_index(self, measurement, key: str) -> int:
        panel_state = self._legacy_panel_state(measurement, key)
        return int(panel_state.get("legacy_yapcor_index", 1))

    def _measurement_display_units_value(self, measurement) -> float:
        metadata = getattr(measurement, "metadata", {})
        if isinstance(metadata, dict) and "legacy_units_value" in metadata:
            try:
                return float(metadata.get("legacy_units_value", 1.0))
            except (TypeError, ValueError):
                return 1.0
        return 1.0

    def _measurement_window_correction(self, measurement) -> float:
        metadata = getattr(measurement, "metadata", {})
        if isinstance(metadata, dict) and "legacy_runtime_wincor" in metadata:
            try:
                return float(metadata.get("legacy_runtime_wincor", 1.0))
            except (TypeError, ValueError):
                return 1.0
        window_name = str(metadata.get("processing_window", "")) if isinstance(metadata, dict) else ""
        if window_name.strip().lower() in {"hann", "hanning"}:
            return 2.0 / 3.0
        if isinstance(metadata, dict) and "legacy_wincor" in metadata:
            try:
                return float(metadata.get("legacy_wincor", 1.0))
            except (TypeError, ValueError):
                return 1.0
        return 1.0

    def _transform_frf_for_trace(
        self,
        measurement,
        cache_key: str,
        trace_name: str,
        values: np.ndarray,
        value_mode: str,
    ) -> np.ndarray:
        reference_name = self._trace_reference_name(trace_name)
        response_name = self._trace_response_name(trace_name)
        reference = self._channel_display_params(measurement, reference_name)
        response = self._channel_display_params(measurement, response_name)
        ref_scale = max(abs(float(reference.get("euscale_fac", 1.0))), 1e-20)
        resp_scale = float(response.get("euscale_fac", 1.0))
        int_vec = self._panel_int_vec(measurement, cache_key)
        if int_vec.size == 0:
            int_vec = 1.0
        panel_state = self._legacy_panel_state(measurement, cache_key)
        yintfac_index = int(panel_state.get("legacy_yintfac_index", 1))
        xfer_int_vec = self._legacy_j_factor(yintfac_index) * np.sqrt(int_vec)
        xfer_int_vec = self._align_vector_to_values(xfer_int_vec, np.asarray(values))
        values = np.asarray(values)[: np.asarray(xfer_int_vec).size] if np.asarray(xfer_int_vec).ndim else np.asarray(values)
        scaled = (resp_scale / ref_scale) * np.asarray(values) * xfer_int_vec
        return self._transform_curve(scaled, value_mode)

    def _transform_cross_spectrum_for_trace(
        self,
        measurement,
        cache_key: str,
        trace_name: str,
        values: np.ndarray,
        value_mode: str,
    ) -> np.ndarray:
        reference_name = self._trace_reference_name(trace_name)
        response_name = self._trace_response_name(trace_name)
        reference = self._channel_display_params(measurement, reference_name)
        response = self._channel_display_params(measurement, response_name)
        ref_scale = float(reference.get("euscale_fac", 1.0))
        resp_scale = float(response.get("euscale_fac", 1.0))
        int_vec = self._panel_int_vec(measurement, cache_key)
        if int_vec.size == 0:
            int_vec = 1.0
        int_vec = self._align_vector_to_values(int_vec, np.asarray(values))
        values = np.asarray(values)[: np.asarray(int_vec).size] if np.asarray(int_vec).ndim else np.asarray(values)
        scaled = (resp_scale * ref_scale) * np.asarray(values) * int_vec
        if value_mode == "dB":
            return 10.0 * np.log10(np.maximum(np.abs(scaled), 1e-307))
        return self._transform_curve(scaled, value_mode)

    def _cumulative_psd_for_trace(
        self,
        measurement,
        cache_key: str,
        trace_name: str,
        values: np.ndarray,
    ) -> tuple[np.ndarray, np.ndarray]:
        freqs = np.asarray(measurement.spectra.get("f", []), dtype=float)
        channel_params = self._channel_display_params(measurement, trace_name)
        int_vec = self._legacy_panel_int_vec(measurement, cache_key)
        if int_vec.size == 0:
            int_vec = 1.0
        psd = self._transform_legacy_autospectrum(
            values,
            "log_power_per_hz",
            self._measurement_rbw(measurement),
            euscale_fac=float(channel_params.get("euscale_fac", 1.0)),
            db_ref=float(channel_params.get("db_ref", 1.0)),
            units_value=self._measurement_display_units_value(measurement),
            wincor=self._measurement_window_correction(measurement),
            yapcor_index=self._panel_yapcor_index(measurement, cache_key),
            int_vec=int_vec,
        )
        count = min(freqs.size, np.asarray(psd).size)
        return compute_cumulative_spectrum(freqs[:count], np.asarray(psd)[:count])

    def _foundation_vibration_for_trace(
        self,
        measurement,
        cache_key: str,
        trace_name: str,
        values: np.ndarray,
    ) -> tuple[np.ndarray, np.ndarray]:
        freqs = np.asarray(measurement.spectra.get("f", []), dtype=float)
        rbw = self._measurement_rbw(measurement)
        channel_params = self._channel_display_params(measurement, trace_name)
        int_vec = self._legacy_panel_int_vec(measurement, cache_key)
        if int_vec.size == 0:
            int_vec = 1.0
        psd = self._transform_legacy_autospectrum(
            values,
            "log_power_per_hz",
            rbw,
            euscale_fac=float(channel_params.get("euscale_fac", 1.0)),
            db_ref=float(channel_params.get("db_ref", 1.0)),
            units_value=self._measurement_display_units_value(measurement),
            wincor=self._measurement_window_correction(measurement),
            yapcor_index=self._panel_yapcor_index(measurement, cache_key),
            int_vec=int_vec,
        )
        count = min(freqs.size, np.asarray(psd).size)
        return compute_third_octave_velocity_rms(freqs[:count], np.asarray(psd)[:count], rbw)

    def _dynamic_stiffness_for_trace(
        self,
        measurement,
        trace_name: str,
        values: np.ndarray,
    ) -> tuple[np.ndarray, np.ndarray]:
        freqs = np.asarray(measurement.spectra.get("f", []), dtype=float)
        reference_name = self._trace_reference_name(trace_name)
        response_name = self._trace_response_name(trace_name)
        reference = self._channel_display_params(measurement, reference_name)
        response = self._channel_display_params(measurement, response_name)
        count = min(freqs.size, np.asarray(values).size)
        return compute_dynamic_stiffness(
            freqs[:count],
            np.asarray(values)[:count],
            float(response.get("euscale_fac", 1.0)),
            float(reference.get("euscale_fac", 1.0)),
        )

    def _plot_measurement_view(self, plot, measurement, mode: str, value_mode: str) -> None:
        legend = plot.plotItem.legend
        colors = self._trace_colors()
        cache_key = "top" if plot is self.top_plot else "bottom"
        reusable_curve_items = dict(self._plot_curve_items[cache_key])
        current_curve_items: dict[str, object] = {}
        current_curve_colors: dict[str, str] = {}
        for overlay_item in self._plot_overlay_items[cache_key]:
            plot.removeItem(overlay_item)
        self._plot_overlay_items[cache_key] = []
        self._set_combo_text_silent(
            self._yscale_combo_for_key(cache_key),
            self._default_yscale_for_value(mode, value_mode),
        )
        raw_visible_names = self._checked_trace_names(cache_key)
        preferred_visible_names = self._preferred_trace_checks.get(cache_key)
        def selected_names(available_names: list[str]) -> set[str]:
            if preferred_visible_names is not None:
                preferred_names = set(preferred_visible_names).intersection(available_names)
                if not preferred_names:
                    preferred_names = set(
                        self._resolve_trace_names(list(preferred_visible_names), available_names)
                    )
                if preferred_names:
                    return preferred_names
            if not raw_visible_names:
                return set()
            resolved_names = self._resolve_trace_names(list(raw_visible_names), available_names)
            return set(resolved_names)

        self._configure_plot_xscale(plot, cache_key)
        if self.overlay_checkbox.isChecked():
            for overlay_curves in self._visible_overlay_curves(cache_key):
                for name, (x_data, y_data) in overlay_curves.items():
                    x_plot, y_plot = self._prepare_curve_xy(cache_key, x_data, y_data)
                    if x_plot.size == 0:
                        continue
                    curve_item = _OverlayPlotDataItem(
                        x_plot,
                        y_plot,
                        pen=self._overlay_pen(name),
                    )
                    curve_item.setProperty("overlayTrace", name)
                    plot.addItem(curve_item)
                    curve_item.setDownsampling(auto=True, method="peak")
                    curve_item.setClipToView(True)
                    curve_item.setZValue(CURVE_Z + 1)
                    curve_item.setCurveClickable(False)
                    self._plot_overlay_items[cache_key].append(curve_item)

        current_curves: dict[str, tuple[np.ndarray, np.ndarray]] = {}
        active_trace_name = self._active_trace_names.get(cache_key)
        def legend_name(trace_name: str) -> str:
            return self._legend_display_name(trace_name, mode)

        def register_curve(
            trace_name: str,
            color: str,
            x_plot: np.ndarray,
            y_plot: np.ndarray,
            *,
            symbol: str | None = None,
            symbol_size: int | None = None,
        ) -> None:
            curve_item = reusable_curve_items.pop(trace_name, None)
            if curve_item is None:
                curve_item = pg.PlotDataItem()
                plot.addItem(curve_item)
            data_options: dict[str, object] = {
                "pen": self._curve_pen(color, trace_name, active_trace_name),
                "name": legend_name(trace_name),
                "symbol": symbol,
                "autoDownsample": True,
                "autoDownsampleFactor": 5.0,
                "downsampleMethod": "peak",
                "clipToView": True,
            }
            if symbol_size is not None:
                data_options["symbolSize"] = symbol_size
            curve_item.setData(x_plot, y_plot, **data_options)
            curve_item.setZValue(CURVE_Z)
            current_curve_items[trace_name] = curve_item
            current_curve_colors[trace_name] = color
            current_curves[trace_name] = (x_plot, y_plot)

        def finish_curves(available_names: list[str]) -> None:
            for stale_item in reusable_curve_items.values():
                plot.removeItem(stale_item)
            self._plot_curve_items[cache_key] = current_curve_items
            self._plot_curve_colors[cache_key] = current_curve_colors
            legend_entries = tuple(
                (trace_name, legend_name(trace_name)) for trace_name in current_curve_items
            )
            if legend is not None and legend_entries != self._plot_legend_entries[cache_key]:
                legend.clear()
                for trace_name, label in legend_entries:
                    legend.addItem(current_curve_items[trace_name], label)
            self._plot_legend_entries[cache_key] = legend_entries
            self._last_plot_cache[cache_key] = current_curves
            self._update_trace_selector(cache_key, current_curves, available_names)

        def color_for(trace_name: str, available_names: list[str] | None = None) -> str:
            # Prefer a packed map over the full available channel set so upper/lower
            # plots share colors even when their visible subsets differ.
            if available_names:
                return self._color_map_for_traces(available_names, colors).get(
                    str(trace_name).strip(),
                    self._color_for_trace(trace_name, colors),
                )
            return self._color_for_trace(trace_name, colors)

        if mode == "time":
            time_t = measurement.time_data["t"]
            available_names = list(measurement.time_data["channels"].keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.time_data["channels"].items()):
                if visible_names and name not in visible_names:
                    continue
                y = self._transform_time_for_trace(measurement, name, values, value_mode)
                x_plot, y_plot = self._prepare_curve_xy(cache_key, time_t, y)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)
            return

        freqs = measurement.spectra["f"]
        if mode == "autospectrum":
            rbw_hz = self._measurement_rbw(measurement)
            metadata = getattr(measurement, "metadata", {})
            panel_state = self._legacy_panel_state(measurement, cache_key)
            int_vec = self._legacy_panel_int_vec(measurement, cache_key)
            if int_vec.size == 0:
                int_vec = 1.0
            available_names = list(measurement.spectra["autospectrum"].keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.spectra["autospectrum"].items()):
                if visible_names and name not in visible_names:
                    continue
                channel_params = self._channel_display_params(measurement, name)
                y = self._transform_legacy_autospectrum(
                    values,
                    value_mode,
                    rbw_hz,
                    euscale_fac=float(channel_params.get("euscale_fac", 1.0)),
                    db_ref=float(channel_params.get("db_ref", 1.0)),
                    units_value=self._measurement_display_units_value(measurement),
                    wincor=self._measurement_window_correction(measurement),
                    yapcor_index=self._panel_yapcor_index(measurement, cache_key),
                    int_vec=int_vec,
                )
                x_plot, y_plot = self._prepare_curve_xy(cache_key, freqs, y)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)
            return
        if mode in {"cumulative_psd", "foundation_vibration"}:
            available_names = list(measurement.spectra["autospectrum"].keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.spectra["autospectrum"].items()):
                if visible_names and name not in visible_names:
                    continue
                if mode == "cumulative_psd":
                    x_values, y_values = self._cumulative_psd_for_trace(
                        measurement, cache_key, name, values
                    )
                else:
                    x_values, y_values = self._foundation_vibration_for_trace(
                        measurement, cache_key, name, values
                    )
                x_plot, y_plot = self._prepare_curve_xy(cache_key, x_values, y_values)
                if x_plot.size == 0:
                    continue
                register_curve(
                    name,
                    color_for(name, available_names),
                    x_plot,
                    y_plot,
                    symbol="o" if mode == "foundation_vibration" else None,
                    symbol_size=5 if mode == "foundation_vibration" else None,
                )
            finish_curves(available_names)
            return
        if mode == "fft":
            available_names = list(measurement.spectra["fft"].keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.spectra["fft"].items()):
                if visible_names and name not in visible_names:
                    continue
                channel_params = self._channel_display_params(measurement, name)
                scale = (
                    abs(float(channel_params.get("euscale_fac", 1.0)))
                    * self._measurement_display_units_value(measurement)
                )
                y = self._transform_curve(np.asarray(values) * scale, value_mode)
                x_plot, y_plot = self._prepare_curve_xy(cache_key, freqs, y)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)
            return
        if mode == "coherence":
            available_names = list(measurement.coherence.keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.coherence.items()):
                if visible_names and name not in visible_names:
                    continue
                x_plot, y_plot = self._prepare_curve_xy(cache_key, freqs, values)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)
            return
        if mode == "frf":
            available_names = list(measurement.frf.keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.frf.items()):
                if visible_names and name not in visible_names:
                    continue
                if value_mode == "nyquist":
                    scaled = self._transform_frf_for_trace(
                        measurement, cache_key, name, values, "raw"
                    )
                    x_plot, y_plot = self._prepare_curve_xy(cache_key, np.real(scaled), np.imag(scaled))
                else:
                    y = self._transform_frf_for_trace(
                        measurement, cache_key, name, values, value_mode
                    )
                    x_plot, y_plot = self._prepare_curve_xy(cache_key, freqs, y)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)
            return
        if mode == "dynamic_stiffness":
            available_names = list(measurement.frf.keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.frf.items()):
                if visible_names and name not in visible_names:
                    continue
                x_values, y_values = self._dynamic_stiffness_for_trace(measurement, name, values)
                x_plot, y_plot = self._prepare_curve_xy(cache_key, x_values, y_values)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)
            return
        if mode == "cross_spectrum":
            available_names = list(measurement.cross_spectra.keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.cross_spectra.items()):
                if visible_names and name not in visible_names:
                    continue
                if value_mode == "nyquist":
                    scaled = self._transform_cross_spectrum_for_trace(
                        measurement, cache_key, name, values, "raw"
                    )
                    x_plot, y_plot = self._prepare_curve_xy(cache_key, np.real(scaled), np.imag(scaled))
                else:
                    y = self._transform_cross_spectrum_for_trace(
                        measurement, cache_key, name, values, value_mode
                    )
                    x_plot, y_plot = self._prepare_curve_xy(cache_key, freqs, y)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)
            return
        if mode in {"auto_correlation", "cross_correlation"}:
            correlation_map = measurement.correlations
            available_names = list(correlation_map.keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(correlation_map.items()):
                if visible_names and name not in visible_names:
                    continue
                time_axis = np.arange(values.shape[-1], dtype=float) / measurement.sample_rate
                y = self._transform_curve(values, value_mode)
                x_plot, y_plot = self._prepare_curve_xy(cache_key, time_axis, y)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)
            return
        if mode == "impulse_response":
            available_names = list(measurement.impulse_responses.keys())
            visible_names = selected_names(available_names)
            for idx, (name, values) in enumerate(measurement.impulse_responses.items()):
                if visible_names and name not in visible_names:
                    continue
                time_axis = np.arange(values.shape[-1], dtype=float) / measurement.sample_rate
                y = self._transform_curve(values, value_mode)
                x_plot, y_plot = self._prepare_curve_xy(cache_key, time_axis, y)
                if x_plot.size == 0:
                    continue
                register_curve(name, color_for(name, available_names), x_plot, y_plot)
            finish_curves(available_names)

    def _overlay_toggled(self, enabled: bool) -> None:
        self.overlay_action.setChecked(enabled)
        self._refresh_current_measurement_view()

    @staticmethod
    def _curve_pen(color: str, trace_name: str, active_trace_name: str | None):
        width = TRACE_ACTIVE_WIDTH if active_trace_name == trace_name else TRACE_CURVE_WIDTH
        return trace_pen(color, width=width)

    def _trace_combo_for_key(self, key: str):
        return self.top_trace_combo if key == "top" else self.bottom_trace_combo

    def _trace_list_for_key(self, key: str):
        return self.top_trace_list if key == "top" else self.bottom_trace_list

    def _trace_display_name(self, trace_name: str) -> str:
        channel_name = trace_name.split("->")[-1]
        for row in range(self.channel_table.rowCount()):
            if self.channel_table.item(row, 1).text() == channel_name:
                label = self.channel_table.item(row, 10).text().strip()
                return label or channel_name
        return trace_name

    def _trace_display_name_for_mode(self, trace_name: str, display_mode: str) -> str:
        if display_mode in {"frf", "coherence", "cross_spectrum", "cross_correlation", "impulse_response"}:
            return self._trace_display_name(self._trace_response_name(trace_name))
        return self._trace_display_name(trace_name)

    def _legend_display_name(self, trace_name: str, display_mode: str) -> str:
        return self._trace_display_name_for_mode(trace_name, display_mode)

    def _trace_aliases(self, trace_name: str) -> set[str]:
        aliases = {trace_name}
        channel_aliases: dict[str, set[str]] = {}
        alias_to_channel: dict[str, str] = {}
        if hasattr(self, "channel_table"):
            for row in range(self.channel_table.rowCount()):
                name_item = self.channel_table.item(row, 1)
                label_item = self.channel_table.item(row, 10)
                if name_item is None:
                    continue
                channel = name_item.text().strip()
                label = label_item.text().strip() if label_item is not None else ""
                if not channel:
                    continue
                row_aliases = {channel, f"Channel {row + 1}", f"Ch {row + 1}"}
                if label:
                    row_aliases.add(label)
                channel_aliases[channel] = row_aliases
                for alias in row_aliases:
                    alias_to_channel.setdefault(alias, channel)

        def endpoint_aliases(endpoint: str) -> set[str]:
            endpoint = endpoint.strip()
            endpoint_set = {endpoint} if endpoint else set()
            channel = alias_to_channel.get(endpoint)
            if channel is not None:
                endpoint_set.update(channel_aliases.get(channel, {channel}))
            return endpoint_set

        if "->" in trace_name:
            left, right = [part.strip() for part in trace_name.split("->", 1)]
            left_aliases = endpoint_aliases(left)
            right_aliases = endpoint_aliases(right)
            for left_alias in left_aliases:
                for right_alias in right_aliases:
                    if left_alias and right_alias:
                        aliases.add(f"{left_alias}->{right_alias}")
        else:
            aliases.update(endpoint_aliases(trace_name))
        return {alias for alias in aliases if alias}

    def _resolve_trace_names(self, requested_names: list[str], available_names: list[str]) -> list[str]:
        if not requested_names or not available_names:
            return []
        alias_to_available: dict[str, str] = {}
        for available in available_names:
            for alias in self._trace_aliases(available):
                alias_to_available.setdefault(alias, available)
        resolved: list[str] = []
        for requested in requested_names:
            requested_text = str(requested).strip()
            candidates = {requested_text}
            if "->" in requested_text:
                left, right = [part.strip() for part in requested_text.split("->", 1)]
                for left_alias in self._trace_aliases(left):
                    for right_alias in self._trace_aliases(right):
                        if left_alias and right_alias:
                            candidates.add(f"{left_alias}->{right_alias}")
            else:
                candidates.update(self._trace_aliases(requested_text))
            for candidate in candidates:
                match = alias_to_available.get(candidate)
                if match and match not in resolved:
                    resolved.append(match)
                    break
        return resolved

    @staticmethod
    def _trace_list_height(row_count: int) -> int:
        visible_rows = min(max(row_count, 1), 4)
        return 4 + visible_rows * 26

    def _update_trace_selector(
        self,
        key: str,
        curves: dict[str, tuple[np.ndarray, np.ndarray]],
        available_names: list[str] | None = None,
    ) -> None:
        combo = self._trace_combo_for_key(key)
        trace_list = self._trace_list_for_key(key)
        names = available_names or list(curves.keys())
        preferred = self._active_trace_names.get(key)
        if preferred not in curves:
            preferred = next(iter(curves), names[0] if names else None)
        self._active_trace_names[key] = preferred
        self._populate_trace_combo(combo, key, names, preferred)
        strip_combo = self.top_trace_strip_combo if key == "top" else self.bottom_trace_strip_combo
        self._populate_trace_combo(strip_combo, key, names, preferred)
        self._sync_trace_list_items(trace_list, key, names)

    def _populate_trace_combo(
        self,
        combo: QtWidgets.QComboBox,
        key: str,
        names: list[str],
        current: str | None = None,
    ) -> None:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        combo.blockSignals(True)
        combo.clear()
        for name in names:
            combo.addItem(self._trace_display_name_for_mode(name, display_mode), name)
        if current is not None:
            index = combo.findData(current)
            if index >= 0:
                combo.setCurrentIndex(index)
        combo.blockSignals(False)

    def _trace_combo_selection_changed(self, key: str) -> None:
        combo = self._trace_combo_for_key(key)
        trace_name = combo.currentData()
        self._trace_selection_changed(key, str(trace_name) if trace_name is not None else "")

    def _sync_trace_strip_from_combo(self, key: str) -> None:
        source = self._trace_combo_for_key(key)
        target = self.top_trace_strip_combo if key == "top" else self.bottom_trace_strip_combo
        trace_name = source.currentData()
        if trace_name is None:
            return
        target.blockSignals(True)
        index = target.findData(trace_name)
        if index >= 0:
            target.setCurrentIndex(index)
        target.blockSignals(False)

    def _sync_trace_combo_from_strip(self, key: str) -> None:
        source = self.top_trace_strip_combo if key == "top" else self.bottom_trace_strip_combo
        target = self._trace_combo_for_key(key)
        trace_name = source.currentData()
        if trace_name is None:
            return
        target.blockSignals(True)
        index = target.findData(trace_name)
        if index >= 0:
            target.setCurrentIndex(index)
        target.blockSignals(False)
        self._trace_selection_changed(key, str(trace_name))

    def _sync_trace_list_items(self, trace_list, key: str, names: list[str]) -> None:
        preferred = self._preferred_trace_checks.get(key)
        if preferred is not None:
            checked_names = set(preferred).intersection(names)
            if not checked_names:
                checked_names = set(self._resolve_trace_names(list(preferred), names))
            self._preferred_trace_checks[key] = None
        else:
            checked_names = self._checked_trace_names(key)
        if not checked_names or checked_names.isdisjoint(names):
            checked_names = set(names)
        trace_list.blockSignals(True)
        trace_list.clear()
        display_mode = self._display_mode(self._display_combo_for_key(key))
        for index, name in enumerate(names, start=1):
            item = QtWidgets.QListWidgetItem(f"{index}  {self._trace_display_name_for_mode(name, display_mode)}")
            item.setSizeHint(QtCore.QSize(0, 26))
            item.setData(QtCore.Qt.UserRole, name)
            item.setFlags(item.flags() | QtCore.Qt.ItemIsUserCheckable)
            item.setCheckState(QtCore.Qt.Checked if name in checked_names else QtCore.Qt.Unchecked)
            trace_list.addItem(item)
        trace_list.setFixedHeight(self._trace_list_height(len(names)))
        trace_list.setVerticalScrollBarPolicy(QtCore.Qt.ScrollBarAlwaysOff)
        trace_list.blockSignals(False)

    def _checked_trace_names(self, key: str) -> set[str]:
        trace_list = self._trace_list_for_key(key)
        names = set()
        for index in range(trace_list.count()):
            item = trace_list.item(index)
            if item.checkState() == QtCore.Qt.Checked:
                names.add(item.data(QtCore.Qt.UserRole) or item.text())
        return names

    def _filter_visible_curves(
        self, key: str, curves: dict[str, tuple[np.ndarray, np.ndarray]]
    ) -> dict[str, tuple[np.ndarray, np.ndarray]]:
        checked = self._checked_trace_names(key)
        if not checked:
            return curves
        return {name: curve for name, curve in curves.items() if name in checked}

    def _trace_visibility_changed(self, key: str) -> None:
        self._trace_checks_user_modified[key] = True
        visible = self._filter_visible_curves(key, self._last_plot_cache.get(key, {}))
        active = self._active_trace_names.get(key)
        if active not in visible and visible:
            self._active_trace_names[key] = next(iter(visible))
        self._refresh_markers(key)
        self._update_marker_readout(key)
        measurement = self.controller.state.measurement
        if measurement is not None:
            self._plot_measurement(measurement)

    def _trace_selection_changed(self, key: str, trace_name: str) -> None:
        self._set_active_plot_key(key)
        self._active_trace_names[key] = trace_name or None
        self._refresh_curve_pens(key)
        self._refresh_markers(key)
        self._update_marker_readout(key)

    def _select_channel_editor_for_trace(self, trace_name: str | None) -> None:
        row = self._channel_row_for_trace(trace_name)
        if row is None or not hasattr(self, "channel_list"):
            return
        if self.channel_list.currentRow() != row:
            self.channel_list.setCurrentRow(row)

    def _channel_row_for_trace(self, trace_name: str | None) -> int | None:
        if not trace_name or not hasattr(self, "channel_table"):
            return None
        response_name = self._trace_response_name(str(trace_name))
        candidates = {str(trace_name), response_name}
        candidates.update(self._trace_aliases(response_name))
        for row in range(self.channel_table.rowCount()):
            if self._channel_aliases_for_table_row(row).intersection(candidates):
                return row
        return None

    def _selected_curve(
        self, key: str
    ) -> tuple[str | None, tuple[np.ndarray, np.ndarray] | None]:
        curves = self._last_plot_cache.get(key, {})
        if not curves:
            return None, None
        trace_name = self._active_trace_names.get(key)
        if trace_name not in curves:
            trace_name = next(iter(curves))
            self._active_trace_names[key] = trace_name
        return trace_name, curves[trace_name]

    def _refresh_curve_pens(self, key: str) -> None:
        active_trace_name = self._active_trace_names.get(key)
        for name, curve_item in self._plot_curve_items.get(key, {}).items():
            if hasattr(curve_item, "setPen"):
                color = self._plot_curve_colors.get(key, {}).get(name, "#00ff00")
                curve_item.setPen(self._curve_pen(color, name, active_trace_name))

    def _refresh_current_measurement_view(self) -> None:
        measurement = self.controller.state.measurement
        if measurement is not None:
            self._plot_measurement(measurement)
        else:
            self._apply_axis_scale("top")
            self._apply_axis_scale("bottom")
            self._refresh_markers("top")
            self._refresh_markers("bottom")
            self._update_marker_readout("top")
            self._update_marker_readout("bottom")

    def _plot_widget_for_key(self, key: str):
        return self.top_plot if key == "top" else self.bottom_plot

    def _xscale_combo_for_key(self, key: str):
        return self.top_xscale_combo if key == "top" else self.bottom_xscale_combo

    def _is_log_xscale(self, key: str) -> bool:
        return self._xscale_combo_for_key(key).currentText() == "log"

    def _is_log_yscale(self, key: str) -> bool:
        display_mode = self._effective_display_mode_for_key(key)
        value_mode = self._analysis_value_mode_for_key(key)
        return (
            self._yscale_combo_for_key(key).currentText() == "log"
            or self._default_yscale_for_value(display_mode, value_mode) == "log"
        )

    def _is_nyquist_display(self, key: str) -> bool:
        return (
            self._effective_display_mode_for_key(key) in {"frf", "cross_spectrum"}
            and self._analysis_value_mode_for_key(key) == "nyquist"
        )

    def _auto_place_plot_legend(self, key: str) -> None:
        place_legend_away_from_curves(
            self._plot_widget_for_key(key),
            self._last_plot_cache.get(key, {}),
            log_x=self._is_log_xscale(key) and not self._is_nyquist_display(key),
            log_y=self._is_log_yscale(key) and not self._is_nyquist_display(key),
            default_offset=(3, 2),
        )

    def _configure_plot_xscale(self, plot, key: str) -> None:
        plot.setLogMode(
            x=self._is_log_xscale(key) and not self._is_nyquist_display(key),
            y=self._is_log_yscale(key) and not self._is_nyquist_display(key),
        )

    def _prepare_curve_xy(
        self, key: str, x_data: np.ndarray, y_data: np.ndarray
    ) -> tuple[np.ndarray, np.ndarray]:
        x_arr = np.asarray(x_data, dtype=float)
        y_arr = np.asarray(y_data)
        if x_arr.size == 0 or y_arr.size == 0:
            return np.array([], dtype=float), np.array([], dtype=float)
        point_count = min(x_arr.size, y_arr.size)
        x_arr = x_arr[:point_count]
        y_arr = y_arr[:point_count]
        if self._is_log_xscale(key) and not self._is_nyquist_display(key):
            positive = x_arr > 0.0
            x_arr = x_arr[positive]
            y_arr = y_arr[positive]
        if self._is_log_yscale(key) and not self._is_nyquist_display(key):
            positive = np.asarray(y_arr, dtype=float) > 0.0
            x_arr = x_arr[positive]
            y_arr = y_arr[positive]
            log_floor = self._legacy_log_floor(key, np.asarray(y_arr, dtype=float))
            if log_floor is not None:
                y_arr = np.maximum(np.asarray(y_arr, dtype=float), log_floor)
        return np.asarray(x_arr, dtype=float), np.asarray(y_arr, dtype=float)

    def _curve_x_extent(self, curves: dict[str, tuple[np.ndarray, np.ndarray]]) -> tuple[float, float] | None:
        mins: list[float] = []
        maxs: list[float] = []
        for x_data, _ in curves.values():
            x_arr = np.asarray(x_data, dtype=float)
            if x_arr.size == 0:
                continue
            mins.append(float(np.min(x_arr)))
            maxs.append(float(np.max(x_arr)))
        if not mins:
            return None
        return min(mins), max(maxs)

    def _curve_y_extent(
        self,
        curves: dict[str, tuple[np.ndarray, np.ndarray]],
        key: str,
        scope: str = "legacy",
    ) -> tuple[float, float] | None:
        if scope not in {"visible", "data"}:
            legacy_extent = self._legacy_y_extent_for_display(key, curves)
            if legacy_extent is not None:
                return legacy_extent
        if scope == "channel_full_scale":
            full_scale_extent = self._full_scale_y_extent_for_display(key, curves)
            if full_scale_extent is not None:
                return full_scale_extent
        x_visible_range = self._current_visible_x_range(key) if scope == "visible" else None
        values: list[np.ndarray] = []
        for x_data, y_data in curves.values():
            x_arr = np.asarray(x_data, dtype=float)
            y_arr = np.asarray(y_data, dtype=float)
            if y_arr.size == 0:
                continue
            if x_visible_range is not None:
                point_count = min(x_arr.size, y_arr.size)
                x_arr = x_arr[:point_count]
                y_arr = y_arr[:point_count]
                visible = (x_arr >= x_visible_range[0]) & (x_arr <= x_visible_range[1])
                y_arr = y_arr[visible]
            if self._is_log_yscale(key) and not self._is_nyquist_display(key):
                y_arr = y_arr[y_arr > 0.0]
            y_arr = y_arr[np.isfinite(y_arr)]
            if y_arr.size == 0:
                continue
            values.append(y_arr)
        if not values:
            return None
        all_values = np.concatenate(values)
        if self._is_log_yscale(key) and not self._is_nyquist_display(key):
            if scope in {"visible", "data"}:
                return float(np.min(all_values)), float(np.max(all_values))
            floor = self._legacy_log_floor(key, all_values)
            if floor is not None:
                ymax = float(np.max(all_values))
                return floor, ymax
        return float(np.min(all_values)), float(np.max(all_values))

    def _current_visible_x_range(self, key: str) -> tuple[float, float] | None:
        plot = self._plot_widget_for_key(key)
        try:
            current_range = plot.viewRange()[0]
        except Exception:
            return None
        xmin, xmax = self._range_from_plot_axis(
            float(current_range[0]),
            float(current_range[1]),
            self._is_log_xscale(key) and not self._is_nyquist_display(key),
        )
        if xmax <= xmin:
            return None
        return xmin, xmax

    def _legacy_y_extent_for_display(
        self, key: str, curves: dict[str, tuple[np.ndarray, np.ndarray]]
    ) -> tuple[float, float] | None:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        value_mode = self._value_mode(self._value_combo_for_key(key))
        if display_mode == "coherence":
            return 0.0, 1.25
        if display_mode in {"frf", "cross_spectrum"}:
            if value_mode == "dB":
                values = self._finite_curve_values(curves, positive_only=False)
                if values.size == 0:
                    return -80.0, 20.0
                top = max(20.0, float(np.nanmax(values)) + 10.0)
                return top - 100.0, top
            if value_mode == "phase":
                return -250.0, 250.0
            if value_mode == "phase_u":
                return -800.0, 250.0
            if value_mode == "mag":
                values = self._finite_curve_values(curves, positive_only=True)
                ymax = float(np.nanmax(values)) if values.size else 1.0
                return 0.0, max(ymax * 1.25, 1e-12)
            if value_mode == "log_mag":
                values = self._finite_curve_values(curves, positive_only=True)
                if values.size == 0:
                    return 1e-8, 1.0
                ymax = max(float(np.nanmax(values)), 1e-20)
                return ymax * 1e-8, ymax * 1.25
        if self._is_nyquist_display(key):
            values = self._finite_curve_values(curves, positive_only=False, include_x=True)
            if values.size == 0:
                return -1.0, 1.0
            ymax = max(float(np.nanmax(np.abs(values))), 1e-12)
            return -1.25 * ymax, 1.25 * ymax
        return None

    @staticmethod
    def _finite_curve_values(
        curves: dict[str, tuple[np.ndarray, np.ndarray]], positive_only: bool, include_x: bool = False
    ) -> np.ndarray:
        values: list[np.ndarray] = []
        for x_data, y_data in curves.values():
            y_arr = np.asarray(y_data, dtype=float)
            y_arr = y_arr[np.isfinite(y_arr)]
            if positive_only:
                y_arr = y_arr[y_arr > 0.0]
            if y_arr.size:
                values.append(y_arr)
            if include_x:
                x_arr = np.asarray(x_data, dtype=float)
                x_arr = x_arr[np.isfinite(x_arr)]
                if positive_only:
                    x_arr = x_arr[x_arr > 0.0]
                if x_arr.size:
                    values.append(x_arr)
        if not values:
            return np.array([], dtype=float)
        return np.concatenate(values)

    def _full_scale_y_extent_for_display(
        self, key: str, curves: dict[str, tuple[np.ndarray, np.ndarray]]
    ) -> tuple[float, float] | None:
        if self._display_mode(self._display_combo_for_key(key)) != "time":
            return None
        focus_trace = self._full_scale_focus_trace_for_display(key, curves)
        if focus_trace is not None:
            focused_full_scale = self._channel_full_scale_extent_by_name(
                self._trace_response_name(focus_trace)
            )
            if focused_full_scale is not None and focused_full_scale > 0.0:
                yover = 1.25
                return -yover * focused_full_scale, yover * focused_full_scale
        return None

    def _full_scale_focus_trace_for_display(
        self, key: str, curves: dict[str, tuple[np.ndarray, np.ndarray]]
    ) -> str | None:
        if not curves:
            return None

        def resolve_candidate(candidate: str | None) -> str | None:
            if not candidate:
                return None
            if candidate in curves:
                return candidate
            candidate_aliases = self._trace_aliases(str(candidate))
            for trace_name in curves:
                if not self._trace_aliases(trace_name).isdisjoint(candidate_aliases):
                    return trace_name
            return None

        focused = resolve_candidate(self._channel_full_scale_focus.get(key))
        if focused is not None:
            return focused
        return None

    def _channel_table_full_scale(self, row: int) -> float:
        if not hasattr(self, "channel_table") or row < 0 or row >= self.channel_table.rowCount():
            return 10.0
        item = self.channel_table.item(row, 9)
        if item is None:
            return 10.0
        return self._parse_full_scale_text(item.text(), 10.0)

    def _channel_aliases_for_table_row(self, row: int) -> set[str]:
        if not hasattr(self, "channel_table") or row < 0 or row >= self.channel_table.rowCount():
            return set()
        name_item = self.channel_table.item(row, 1)
        label_item = self.channel_table.item(row, 10)
        aliases = {
            f"Ch {row + 1}",
            f"Channel {row + 1}",
        }
        if name_item is not None and name_item.text().strip():
            aliases.add(name_item.text().strip())
        if label_item is not None and label_item.text().strip():
            aliases.add(label_item.text().strip())
        return aliases

    def _channel_full_scale_by_name(self, channel_name: str) -> float | None:
        normalized_name = channel_name.strip()
        if hasattr(self, "channel_table"):
            for row in range(self.channel_table.rowCount()):
                full_scale_item = self.channel_table.item(row, 9)
                if full_scale_item is None:
                    continue
                if normalized_name not in self._channel_aliases_for_table_row(row):
                    continue
                full_scale = self._parse_full_scale_text(full_scale_item.text(), 10.0)
                return full_scale if full_scale > 0.0 else None
        for channel in self.controller.state.session.ai_channels:
            if channel.name == normalized_name or channel.label == normalized_name:
                full_scale = float(channel.full_scale)
                return full_scale if full_scale > 0.0 else None
        return None

    def _channel_full_scale_extent_by_name(self, channel_name: str) -> float | None:
        normalized_name = channel_name.strip()
        if hasattr(self, "channel_table"):
            for row in range(self.channel_table.rowCount()):
                if normalized_name not in self._channel_aliases_for_table_row(row):
                    continue
                full_scale = self._channel_table_full_scale(row)
                sensitivity_item = self.channel_table.item(row, 7)
                sensitivity = self._parse_float(sensitivity_item.text(), 1.0) if sensitivity_item is not None else 1.0
                per_eu_item = self.channel_table.item(row, 12)
                per_eu_mode = per_eu_item.text() if per_eu_item is not None else "/Volt"
                if full_scale > 0.0:
                    return abs(full_scale * self._effective_euscale_fac(sensitivity, per_eu_mode))
                return None
        for channel in self.controller.state.session.ai_channels:
            if channel.name == normalized_name or channel.label == normalized_name:
                full_scale = float(channel.full_scale)
                if full_scale > 0.0:
                    return abs(
                        full_scale
                        * self._effective_euscale_fac(
                            channel.sensitivity, channel.per_eu_mode
                        )
                    )
        return None

    def _refresh_full_scale_axis_ranges_for_channels(
        self, channel_names: list[str], force_auto_y: bool = False, *, automatic: bool = False
    ) -> None:
        changed: set[str] = set()
        for name in channel_names:
            changed.update(self._trace_aliases(name))
        if not changed:
            return
        for key in ("top", "bottom"):
            if self._display_mode(self._display_combo_for_key(key)) != "time":
                continue
            if self._manual_y_ranges.get(key) is not None and not force_auto_y:
                continue
            curves = self._last_plot_cache.get(key, {})
            if not curves:
                continue
            visible_channels: set[str] = set()
            focus_trace_name: str | None = None
            for name in curves:
                aliases = self._trace_aliases(name)
                visible_channels.update(aliases)
                if focus_trace_name is None and not aliases.isdisjoint(changed):
                    focus_trace_name = name
            if visible_channels.isdisjoint(changed):
                continue
            if force_auto_y:
                self._manual_y_ranges[key] = None
            if not automatic and getattr(self, "_first_hit_locked_channel", None) is not None:
                self._first_hit_axis_overrides.add(key)
            self._channel_full_scale_focus[key] = focus_trace_name or self._active_trace_names.get(key)
            self._auto_y_follow_visible_x[key] = False
            self._apply_axis_scale(key, preserve_x=True, y_scope="channel_full_scale")

    def _legacy_log_floor(self, key: str, values: np.ndarray) -> float | None:
        positive = np.asarray(values, dtype=float)
        positive = positive[np.isfinite(positive) & (positive > 0.0)]
        if positive.size == 0:
            return None
        ymax = float(np.max(positive))
        if ymax <= 0.0:
            return None
        display_mode = self._display_mode(self._display_combo_for_key(key))
        value_mode = self._value_mode(self._value_combo_for_key(key))
        if display_mode == "autospectrum":
            if value_mode in {"log_linear", "log_linear_per_sqrt_hz"}:
                return ymax * 1e-6
            if value_mode in {"log_power", "log_power_per_hz", "log_pk", "log_p2p"}:
                return ymax * 1e-12
        if display_mode in {"frf", "cross_spectrum"} and value_mode == "log_mag":
            return ymax * 1e-8
        return float(np.min(positive))

    @staticmethod
    def _range_for_plot_axis(min_value: float, max_value: float, log_enabled: bool) -> tuple[float, float]:
        if not log_enabled:
            return min_value, max_value
        return np.log10(max(min_value, 1e-300)), np.log10(max(max_value, 1e-300))

    @staticmethod
    def _safe_axis_extent(
        min_value: float,
        max_value: float,
        *,
        log_enabled: bool,
    ) -> tuple[float, float]:
        if not np.isfinite(min_value) or not np.isfinite(max_value):
            return (1e-12, 1.0) if log_enabled else (-1.0, 1.0)
        minimum = float(min(min_value, max_value))
        maximum = float(max(min_value, max_value))
        if log_enabled:
            minimum = max(minimum, 1e-300)
            maximum = max(maximum, minimum)
            if maximum > minimum:
                return minimum, maximum
            factor = 10.0 ** 0.05
            return minimum / factor, minimum * factor
        if maximum > minimum:
            return minimum, maximum
        span = max(abs(minimum), 1.0) * 0.05
        return minimum - span, maximum + span

    @staticmethod
    def _range_from_plot_axis(min_value: float, max_value: float, log_enabled: bool) -> tuple[float, float]:
        if not log_enabled:
            return min_value, max_value
        return 10.0 ** min_value, 10.0 ** max_value

    def _x_to_plot_coord(self, key: str, value: float) -> float:
        if self._is_log_xscale(key) and not self._is_nyquist_display(key):
            return float(np.log10(max(value, 1e-300)))
        return value

    def _x_from_plot_coord(self, key: str, value: float) -> float:
        if self._is_log_xscale(key) and not self._is_nyquist_display(key):
            return float(10.0 ** value)
        return value

    def _y_to_plot_coord(self, key: str, value: float) -> float:
        if self._is_log_yscale(key) and not self._is_nyquist_display(key):
            return float(np.log10(max(value, 1e-300)))
        return value

    def _y_from_plot_coord(self, key: str, value: float) -> float:
        if self._is_log_yscale(key) and not self._is_nyquist_display(key):
            return float(10.0 ** value)
        return value

    def _apply_axis_scale(
        self,
        key: str,
        preserve_x: bool = False,
        y_scope: str = "legacy",
    ) -> None:
        plot = self._plot_widget_for_key(key)
        self._configure_plot_xscale(plot, key)
        self._axis_scaling_key = key
        manual_range = self._manual_x_ranges[key]
        has_manual_x = manual_range is not None
        try:
            has_legacy_x = False
            current_curves = dict(self._last_plot_cache.get(key, {}))
            overlay_curves_for_range = {}
            if self.overlay_checkbox.isChecked():
                for index, overlay_curves in enumerate(self._visible_overlay_curves(key)):
                    for name, (x_data, y_data) in overlay_curves.items():
                        x_data, y_data = self._prepare_curve_xy(key, x_data, y_data)
                        if x_data.size:
                            overlay_curves_for_range[f"overlay:{index}:{name}"] = (x_data, y_data)
            current_curves.update(overlay_curves_for_range)
            if not preserve_x:
                if has_manual_x:
                    xmin, xmax = manual_range
                else:
                    legacy_x_extent = self._legacy_x_extent_for_display(key, current_curves)
                    if legacy_x_extent is not None:
                        has_legacy_x = True
                        xmin, xmax = legacy_x_extent
                    else:
                        extents: list[tuple[float, float]] = []
                        current_extent = self._curve_x_extent(current_curves)
                        if current_extent is not None:
                            extents.append(current_extent)
                        if not extents:
                            return
                        xmin = min(item[0] for item in extents)
                        xmax = max(item[1] for item in extents)
                xmin, xmax = self._safe_axis_extent(
                    xmin,
                    xmax,
                    log_enabled=self._is_log_xscale(key) and not self._is_nyquist_display(key),
                )
                x_range = self._range_for_plot_axis(
                    xmin,
                    xmax,
                    self._is_log_xscale(key) and not self._is_nyquist_display(key),
                )
                plot.setXRange(x_range[0], x_range[1], padding=0.0 if has_manual_x or has_legacy_x else 0.02)
            manual_y_range = self._manual_y_ranges[key]
            has_manual_y = manual_y_range is not None
            if has_manual_y:
                ymin, ymax = manual_y_range
            else:
                y_extent = self._curve_y_extent(current_curves, key, scope=y_scope)
                # Include overlays even when a legacy preset or channel range sets the base limits.
                overlay_extent = self._curve_y_extent(
                    overlay_curves_for_range, key,
                    scope="visible" if y_scope == "visible" else "data",
                )
                if overlay_extent is not None:
                    y_extent = overlay_extent if y_extent is None else (
                        min(y_extent[0], overlay_extent[0]), max(y_extent[1], overlay_extent[1]),
                    )
                if y_extent is None:
                    return
                ymin, ymax = y_extent
            ymin, ymax = self._safe_axis_extent(
                ymin,
                ymax,
                log_enabled=self._is_log_yscale(key) and not self._is_nyquist_display(key),
            )
            y_range = self._range_for_plot_axis(
                ymin,
                ymax,
                self._is_log_yscale(key) and not self._is_nyquist_display(key),
            )
            view_box = plot.getPlotItem().vb
            view_box.enableAutoRange(axis=pg.ViewBox.XAxis, enable=False)
            view_box.enableAutoRange(axis=pg.ViewBox.YAxis, enable=False)
            has_legacy_y = (
                not has_manual_y
                and y_scope != "visible"
                and self._legacy_y_extent_for_display(key, current_curves) is not None
            )
            plot.setYRange(y_range[0], y_range[1], padding=0.0 if has_manual_y or has_legacy_y else 0.05)
        finally:
            self._axis_scaling_key = None
            self._auto_place_plot_legend(key)

    def _legacy_x_extent_for_display(
        self, key: str, curves: dict[str, tuple[np.ndarray, np.ndarray]]
    ) -> tuple[float, float] | None:
        if not self._is_nyquist_display(key):
            return None
        values: list[np.ndarray] = []
        for x_data, y_data in curves.values():
            x_arr = np.asarray(x_data, dtype=float)
            y_arr = np.asarray(y_data, dtype=float)
            combined = np.concatenate(
                [x_arr[np.isfinite(x_arr)], y_arr[np.isfinite(y_arr)]]
            )
            if combined.size:
                values.append(combined)
        if not values:
            return -1.0, 1.0
        max_abs = max(float(np.nanmax(np.abs(np.concatenate(values)))), 1e-12)
        return -1.25 * max_abs, 1.25 * max_abs

    def _auto_scale_plot(self, key: str) -> None:
        self._manual_x_ranges[key] = None
        self._apply_axis_scale(
            key,
            y_scope=self._axis_y_scope_for_plot(key),
        )
        self.statusBar().showMessage(f"Auto-scaled {key} X axis")

    def _auto_scale_plot_xy(self, key: str) -> None:
        if getattr(self, "_first_hit_locked_channel", None) is not None:
            self._first_hit_axis_overrides.add(key)
        self._manual_x_ranges[key] = None
        self._manual_y_ranges[key] = None
        self._channel_full_scale_focus[key] = None
        self._auto_y_follow_visible_x[key] = True
        self._apply_axis_scale(key, y_scope="visible")
        self.statusBar().showMessage(f"Auto-scaled {key} X/Y axes")

    def _auto_fit_y_to_visible_x(self, key: str) -> None:
        if getattr(self, "_first_hit_locked_channel", None) is not None:
            self._first_hit_axis_overrides.add(key)
        self._manual_y_ranges[key] = None
        self._channel_full_scale_focus[key] = None
        self._apply_axis_scale(key, preserve_x=True, y_scope="visible")
        self.statusBar().showMessage(f"Auto-fit {key} Y axis to visible X range")

    def _zoom_plot_to_view_rect(self, key: str, start_point, stop_point) -> bool:
        x0 = float(start_point.x())
        x1 = float(stop_point.x())
        y0 = float(start_point.y())
        y1 = float(stop_point.y())
        if abs(x1 - x0) < 1e-9 or abs(y1 - y0) < 1e-9:
            return False
        xmin = self._x_from_plot_coord(key, min(x0, x1))
        xmax = self._x_from_plot_coord(key, max(x0, x1))
        ymin = self._y_from_plot_coord(key, min(y0, y1))
        ymax = self._y_from_plot_coord(key, max(y0, y1))
        applied = self._set_manual_xy_values(
            key,
            xmin,
            xmax,
            ymin,
            ymax,
            auto_x=False,
            auto_y=False,
        )
        if applied:
            self.statusBar().showMessage(f"Zoomed {key} axis range")
        return applied

    def _set_manual_xy_values(
        self,
        key: str,
        xmin: float | None,
        xmax: float | None,
        ymin: float | None,
        ymax: float | None,
        auto_x: bool = False,
        auto_y: bool = False,
    ) -> bool:
        if auto_x:
            self._manual_x_ranges[key] = None
        else:
            if xmin is None or xmax is None:
                return False
            if self._is_log_xscale(key) and not self._is_nyquist_display(key) and (xmin <= 0.0 or xmax <= 0.0):
                QtWidgets.QMessageBox.warning(
                    self,
                    "Invalid Range",
                    "Log X scale requires both limits to be positive.",
                )
                return False
            if xmax <= xmin:
                QtWidgets.QMessageBox.warning(
                    self,
                    "Invalid Range",
                    "X max must be greater than X min.",
                )
                return False
            self._manual_x_ranges[key] = (float(xmin), float(xmax))

        if auto_y:
            self._manual_y_ranges[key] = None
            self._channel_full_scale_focus[key] = None
            self._auto_y_follow_visible_x[key] = True
        else:
            if ymin is None or ymax is None:
                return False
            if self._is_log_yscale(key) and not self._is_nyquist_display(key) and (ymin <= 0.0 or ymax <= 0.0):
                QtWidgets.QMessageBox.warning(
                    self,
                    "Invalid Range",
                    "Log Y scale requires both limits to be positive.",
                )
                return False
            if ymax <= ymin:
                QtWidgets.QMessageBox.warning(
                    self,
                    "Invalid Range",
                    "Y max must be greater than Y min.",
                )
                return False
            self._manual_y_ranges[key] = (float(ymin), float(ymax))
            self._auto_y_follow_visible_x[key] = False

        self._apply_axis_scale(
            key,
            y_scope=self._axis_y_scope_for_plot(key),
        )
        self.statusBar().showMessage(f"Updated {key} axis ranges")
        return True

    def _set_manual_xy_range(self, key: str) -> bool:
        plot = self._plot_widget_for_key(key)
        current_x, current_y = plot.viewRange()
        default_xmin, default_xmax = self._range_from_plot_axis(
            float(current_x[0]),
            float(current_x[1]),
            self._is_log_xscale(key) and not self._is_nyquist_display(key),
        )
        default_ymin, default_ymax = self._range_from_plot_axis(
            float(current_y[0]),
            float(current_y[1]),
            self._is_log_yscale(key) and not self._is_nyquist_display(key),
        )
        dialog = QtWidgets.QDialog(self)
        dialog.setWindowTitle(f"{key.title()} Axis Range")
        dialog.setModal(True)
        dialog.setStyleSheet(self.styleSheet())
        layout = QtWidgets.QVBoxLayout(dialog)
        layout.setContentsMargins(12, 10, 12, 10)
        form = QtWidgets.QFormLayout()
        form.setLabelAlignment(QtCore.Qt.AlignRight)
        x_auto = QtWidgets.QCheckBox("Auto")
        y_auto = QtWidgets.QCheckBox("Auto")
        x_auto.setChecked(self._manual_x_ranges.get(key) is None)
        y_auto.setChecked(self._manual_y_ranges.get(key) is None)
        x_min_edit = QtWidgets.QLineEdit(f"{default_xmin:.6g}")
        x_max_edit = QtWidgets.QLineEdit(f"{default_xmax:.6g}")
        y_min_edit = QtWidgets.QLineEdit(f"{default_ymin:.6g}")
        y_max_edit = QtWidgets.QLineEdit(f"{default_ymax:.6g}")
        for edit in (x_min_edit, x_max_edit, y_min_edit, y_max_edit):
            edit.setMinimumWidth(96)

        def _range_row(auto_box: QtWidgets.QCheckBox, min_edit: QtWidgets.QLineEdit, max_edit: QtWidgets.QLineEdit) -> QtWidgets.QWidget:
            row = QtWidgets.QWidget()
            row_layout = QtWidgets.QHBoxLayout(row)
            row_layout.setContentsMargins(0, 0, 0, 0)
            row_layout.setSpacing(6)
            row_layout.addWidget(auto_box)
            row_layout.addWidget(QtWidgets.QLabel("min"))
            row_layout.addWidget(min_edit)
            row_layout.addWidget(QtWidgets.QLabel("max"))
            row_layout.addWidget(max_edit)
            return row

        def _sync_enabled() -> None:
            for edit in (x_min_edit, x_max_edit):
                edit.setEnabled(not x_auto.isChecked())
            for edit in (y_min_edit, y_max_edit):
                edit.setEnabled(not y_auto.isChecked())

        x_auto.toggled.connect(_sync_enabled)
        y_auto.toggled.connect(_sync_enabled)
        _sync_enabled()
        form.addRow("X Range", _range_row(x_auto, x_min_edit, x_max_edit))
        form.addRow("Y Range", _range_row(y_auto, y_min_edit, y_max_edit))
        layout.addLayout(form)
        buttons = QtWidgets.QDialogButtonBox(
            QtWidgets.QDialogButtonBox.Apply | QtWidgets.QDialogButtonBox.Cancel
        )
        buttons.button(QtWidgets.QDialogButtonBox.Apply).setText("Apply")
        buttons.button(QtWidgets.QDialogButtonBox.Cancel).setText("Cancel")
        layout.addWidget(buttons)

        def _apply_and_close() -> None:
            try:
                xmin = None if x_auto.isChecked() else float(x_min_edit.text())
                xmax = None if x_auto.isChecked() else float(x_max_edit.text())
                ymin = None if y_auto.isChecked() else float(y_min_edit.text())
                ymax = None if y_auto.isChecked() else float(y_max_edit.text())
            except ValueError:
                QtWidgets.QMessageBox.warning(dialog, "Invalid Range", "Please enter numeric axis limits.")
                return
            if self._set_manual_xy_values(
                key,
                xmin,
                xmax,
                ymin,
                ymax,
                auto_x=x_auto.isChecked(),
                auto_y=y_auto.isChecked(),
            ):
                dialog.accept()

        buttons.clicked.connect(
            lambda button: (
                _apply_and_close()
                if buttons.standardButton(button) == QtWidgets.QDialogButtonBox.Apply
                else dialog.reject()
            )
        )
        return dialog.exec() == QtWidgets.QDialog.Accepted

    def _set_manual_x_range(self, key: str) -> None:
        plot = self._plot_widget_for_key(key)
        current_range = plot.viewRange()[0]
        default_min, default_max = self._range_from_plot_axis(
            float(current_range[0]),
            float(current_range[1]),
            self._is_log_xscale(key) and not self._is_nyquist_display(key),
        )
        xmin, ok = QtWidgets.QInputDialog.getDouble(
            self,
            f"{key.title()} X Range",
            "X min",
            default_min,
            decimals=6,
        )
        if not ok:
            return
        xmax, ok = QtWidgets.QInputDialog.getDouble(
            self,
            f"{key.title()} X Range",
            "X max",
            default_max,
            decimals=6,
        )
        if not ok:
            return
        if self._is_log_xscale(key) and (xmin <= 0.0 or xmax <= 0.0):
            QtWidgets.QMessageBox.warning(
                self,
                "Invalid Range",
                "Log X scale requires both limits to be positive.",
            )
            return
        if xmax <= xmin:
            QtWidgets.QMessageBox.warning(
                self,
                "Invalid Range",
                "X max must be greater than X min.",
            )
            return
        self._manual_x_ranges[key] = (xmin, xmax)
        self._apply_axis_scale(key)
        self.statusBar().showMessage(f"Set {key} X range to {xmin:.4g} .. {xmax:.4g}")

    def _set_manual_y_range(self, key: str) -> None:
        plot = self._plot_widget_for_key(key)
        current_range = plot.viewRange()[1]
        default_min, default_max = self._range_from_plot_axis(
            float(current_range[0]),
            float(current_range[1]),
            self._is_log_yscale(key) and not self._is_nyquist_display(key),
        )
        ymin, ok = QtWidgets.QInputDialog.getDouble(
            self,
            f"{key.title()} Y Range",
            "Y min",
            default_min,
            decimals=6,
        )
        if not ok:
            return
        ymax, ok = QtWidgets.QInputDialog.getDouble(
            self,
            f"{key.title()} Y Range",
            "Y max",
            default_max,
            decimals=6,
        )
        if not ok:
            return
        if self._is_log_yscale(key) and (ymin <= 0.0 or ymax <= 0.0):
            QtWidgets.QMessageBox.warning(
                self,
                "Invalid Range",
                "Log Y scale requires both limits to be positive.",
            )
            return
        if ymax <= ymin:
            QtWidgets.QMessageBox.warning(
                self,
                "Invalid Range",
                "Y max must be greater than Y min.",
            )
            return
        self._auto_y_follow_visible_x[key] = False
        self._channel_full_scale_focus[key] = None
        self._manual_y_ranges[key] = (ymin, ymax)
        self._apply_axis_scale(key, preserve_x=True)
        self.statusBar().showMessage(f"Set {key} Y range to {ymin:.4g} .. {ymax:.4g}")

    def _refresh_markers(self, key: str) -> None:
        visible = self._markers_enabled
        trace_name, curve = self._selected_curve(key)
        for index, line in enumerate(self._marker_lines[key]):
            position = self._marker_positions[key][index]
            line.setVisible(visible and position is not None)
            if visible and position is not None:
                line.setValue(self._x_to_plot_coord(key, position))
            point = self._marker_points[key][index]
            text = self._marker_texts[key][index]
            if not visible or position is None or curve is None:
                point.setData([], [])
                point.setVisible(False)
                text.setVisible(False)
                continue
            x_data, y_data = curve
            marker_y = self._nearest_y_for_curve(x_data, y_data, position)
            if marker_y is None:
                point.setData([], [])
                point.setVisible(False)
                text.setVisible(False)
                continue
            point.setData([self._x_to_plot_coord(key, position)], [self._y_to_plot_coord(key, marker_y)])
            point.setVisible(True)
            text.setText(
                f"{'A' if index == 0 else 'B'}\nX={position:.6g}\nY={marker_y:.6g}"
            )
            text.setPos(self._x_to_plot_coord(key, position), self._y_to_plot_coord(key, marker_y))
            text.setVisible(True)

    @staticmethod
    def _nearest_y_for_curve(
        x_data: np.ndarray, y_data: np.ndarray, marker_x: float
    ) -> float | None:
        x_arr = np.asarray(x_data, dtype=float)
        y_arr = np.asarray(y_data, dtype=float)
        if x_arr.size == 0 or y_arr.size == 0:
            return None
        index = int(np.clip(np.searchsorted(x_arr, marker_x), 0, x_arr.size - 1))
        if index > 0 and abs(x_arr[index - 1] - marker_x) <= abs(x_arr[index] - marker_x):
            index -= 1
        return float(y_arr[index])

    def _nearest_curve_point(self, key: str, marker_x: float) -> tuple[float | None, float | None]:
        _trace_name, curve = self._selected_curve(key)
        if curve is None:
            return None, None
        x_data, y_data = curve
        x_arr = np.asarray(x_data, dtype=float)
        y_arr = np.asarray(y_data, dtype=float)
        if x_arr.size == 0 or y_arr.size == 0:
            return None, None
        index = int(np.clip(np.searchsorted(x_arr, marker_x), 0, x_arr.size - 1))
        if index > 0 and abs(x_arr[index - 1] - marker_x) <= abs(x_arr[index] - marker_x):
            index -= 1
        return float(x_arr[index]), float(y_arr[index])

    def _nearest_curve_point_by_x_for_trace(
        self, key: str, trace_name: str | None, marker_x: float
    ) -> tuple[float | None, float | None, str | None]:
        curves = self._last_plot_cache.get(key, {})
        if not curves:
            return None, None, None
        resolved_trace = trace_name if trace_name in curves else None
        if resolved_trace is None:
            resolved_trace = next(iter(curves))
        x_data, y_data = curves[resolved_trace]
        x_arr = np.asarray(x_data, dtype=float)
        y_arr = np.asarray(y_data, dtype=float)
        if x_arr.size == 0 or y_arr.size == 0:
            return None, None, resolved_trace
        point_count = min(x_arr.size, y_arr.size)
        x_arr = x_arr[:point_count]
        y_arr = y_arr[:point_count]
        finite = np.isfinite(x_arr) & np.isfinite(y_arr)
        if not np.any(finite):
            return None, None, resolved_trace
        x_arr = x_arr[finite]
        y_arr = y_arr[finite]
        index = int(np.clip(np.searchsorted(x_arr, marker_x), 0, x_arr.size - 1))
        if index > 0 and abs(x_arr[index - 1] - marker_x) <= abs(x_arr[index] - marker_x):
            index -= 1
        return float(x_arr[index]), float(y_arr[index]), resolved_trace

    def _refresh_cursor_for_current_curve(self, key: str) -> None:
        if not self._cursor_enabled:
            return
        cursor = self._cursor_positions.get(key)
        if cursor is None:
            return
        cursor_x, _cursor_y = cursor
        trace_name = self._active_trace_names.get(key)
        next_x, next_y, resolved_trace = self._nearest_curve_point_by_x_for_trace(
            key, trace_name, cursor_x
        )
        if next_x is None or next_y is None:
            return
        self._set_cursor_position(key, next_x, next_y, resolved_trace, announce=False)

    def _nearest_curve_point_2d(
        self, key: str, click_x: float, click_y: float
    ) -> tuple[float | None, float | None]:
        _trace_name, curve = self._selected_curve(key)
        if curve is None:
            return None, None
        x_data, y_data = curve
        x_arr = np.asarray(x_data, dtype=float)
        y_arr = np.asarray(y_data, dtype=float)
        if x_arr.size == 0 or y_arr.size == 0:
            return None, None
        point_count = min(x_arr.size, y_arr.size)
        x_arr = x_arr[:point_count]
        y_arr = y_arr[:point_count]
        finite = np.isfinite(x_arr) & np.isfinite(y_arr)
        if not np.any(finite):
            return None, None
        x_arr = x_arr[finite]
        y_arr = y_arr[finite]
        plot = self._plot_widget_for_key(key)
        x_range, y_range = plot.viewRange()
        x_span = max(abs(x_range[1] - x_range[0]), 1e-9)
        y_span = max(abs(y_range[1] - y_range[0]), 1e-9)
        click_plot_x = self._x_to_plot_coord(key, click_x)
        click_plot_y = self._y_to_plot_coord(key, click_y)
        plot_x = np.asarray([self._x_to_plot_coord(key, float(value)) for value in x_arr])
        plot_y = np.asarray([self._y_to_plot_coord(key, float(value)) for value in y_arr])
        scores = ((plot_x - click_plot_x) / x_span) ** 2 + ((plot_y - click_plot_y) / y_span) ** 2
        index = int(np.nanargmin(scores))
        return float(x_arr[index]), float(y_arr[index])

    def _nearest_trace_name(self, key: str, click_x: float, click_y: float) -> str | None:
        curves = self._last_plot_cache.get(key, {})
        if not curves:
            return None
        best_name: str | None = None
        best_score: float | None = None
        plot = self._plot_widget_for_key(key)
        x_range, y_range = plot.viewRange()
        x_span = max(abs(x_range[1] - x_range[0]), 1e-9)
        y_span = max(abs(y_range[1] - y_range[0]), 1e-9)
        click_plot_x = self._x_to_plot_coord(key, click_x)
        click_plot_y = self._y_to_plot_coord(key, click_y)
        for name, (x_data, y_data) in curves.items():
            x_arr = np.asarray(x_data, dtype=float)
            y_arr = np.asarray(y_data, dtype=float)
            if x_arr.size == 0 or y_arr.size == 0:
                continue
            index = int(np.clip(np.searchsorted(x_arr, click_x), 0, x_arr.size - 1))
            if index > 0 and abs(x_arr[index - 1] - click_x) <= abs(x_arr[index] - click_x):
                index -= 1
            dx = (self._x_to_plot_coord(key, float(x_arr[index])) - click_plot_x) / x_span
            dy = (self._y_to_plot_coord(key, float(y_arr[index])) - click_plot_y) / y_span
            score = dx * dx + dy * dy
            if best_score is None or score < best_score:
                best_score = score
                best_name = name
        return best_name

    def _update_marker_readout(self, key: str) -> None:
        label = self.top_marker_label if key == "top" else self.bottom_marker_label
        fields = self.top_marker_fields if key == "top" else self.bottom_marker_fields
        if not self._markers_enabled:
            label.setText(f"{key.title()} Marker: off")
            self._set_marker_fields(fields, "off")
            return
        trace_name, curve = self._selected_curve(key)
        if curve is None or trace_name is None:
            label.setText(f"{key.title()} Marker: --")
            self._set_marker_fields(fields, None)
            return
        x_data, y_data = curve
        positions = self._marker_positions[key]
        parts: list[str] = []
        values: list[tuple[float, float]] = []
        for name, marker_x in zip(("A", "B"), positions):
            if marker_x is None:
                parts.append(f"{name}=--")
                continue
            marker_y = self._nearest_y_for_curve(x_data, y_data, marker_x)
            if marker_y is None:
                parts.append(f"{name}=--")
                continue
            values.append((float(marker_x), float(marker_y)))
            parts.append(f"{name}({marker_x:.4g}, {marker_y:.4g})")
        if len(values) == 2:
            dx = values[1][0] - values[0][0]
            dy = values[1][1] - values[0][1]
            parts.append(f"dX={dx:.4g}")
            parts.append(f"dY={dy:.4g}")
        label.setText(f"{key.title()} Marker [{trace_name}]: " + " | ".join(parts))
        self._set_marker_fields(fields, trace_name, values)

    @staticmethod
    def _format_marker_value(value: float | None) -> str:
        if value is None:
            return "--"
        return f"{value:.6g}"

    def _set_marker_fields(
        self,
        fields: dict[str, QtWidgets.QLabel],
        trace_name: str | None,
        values: list[tuple[float, float]] | None = None,
    ) -> None:
        if trace_name == "off":
            fields["trace"].setText("off")
            for key in ("x1", "y1", "x2", "y2", "dx", "dy"):
                fields[key].setText("--")
            return
        if trace_name is None:
            for key in ("trace", "x1", "y1", "x2", "y2", "dx", "dy"):
                fields[key].setText("--")
            return
        fields["trace"].setText(trace_name)
        marker_a = values[0] if values and len(values) >= 1 else (None, None)
        marker_b = values[1] if values and len(values) >= 2 else (None, None)
        fields["x1"].setText(self._format_marker_value(marker_a[0]))
        fields["y1"].setText(self._format_marker_value(marker_a[1]))
        fields["x2"].setText(self._format_marker_value(marker_b[0]))
        fields["y2"].setText(self._format_marker_value(marker_b[1]))
        if values and len(values) >= 2:
            fields["dx"].setText(self._format_marker_value(values[1][0] - values[0][0]))
            fields["dy"].setText(self._format_marker_value(values[1][1] - values[0][1]))
        else:
            fields["dx"].setText("--")
            fields["dy"].setText("--")

    def _find_trace_extremum(self, key: str, mode: str) -> None:
        trace_name, curve = self._selected_curve(key)
        if curve is None or trace_name is None:
            self.statusBar().showMessage(f"No {key} trace is available for {mode} search")
            return
        x_data, y_data = curve
        x_arr = np.asarray(x_data, dtype=float)
        y_arr = np.asarray(y_data, dtype=float)
        if x_arr.size == 0 or y_arr.size == 0:
            self.statusBar().showMessage(f"No {key} samples are available for {mode} search")
            return
        plot = self._plot_widget_for_key(key)
        xmin, xmax = plot.viewRange()[0]
        xmin = self._x_from_plot_coord(key, float(xmin))
        xmax = self._x_from_plot_coord(key, float(xmax))
        visible = (x_arr >= xmin) & (x_arr <= xmax)
        if np.any(visible):
            search_x = x_arr[visible]
            search_y = y_arr[visible]
        else:
            search_x = x_arr
            search_y = y_arr
        index = int(np.argmax(search_y) if mode == "peak" else np.argmin(search_y))
        cursor_x = float(search_x[index])
        cursor_y = float(search_y[index])
        self._set_cursor_position(key, cursor_x, cursor_y, trace_name, announce=False)
        self.statusBar().showMessage(
            f"{key.title()} {mode} cursor on {trace_name}: x={cursor_x:.4g}, y={cursor_y:.4g}"
        )

    def _overlay_pen(self, name: str):
        color = QtGui.QColor(self._color_for_trace(name))
        hue = (max(0.0, color.hslHueF()) + 0.45) % 1.0
        lightness = 0.75 if self._theme()["plot_bg"] == self.UI_THEMES["dark"]["plot_bg"] else 0.34
        color.setHslF(hue, 0.65, lightness)
        pen = pg.mkPen(color, width=1.0)
        pen.setCapStyle(QtCore.Qt.FlatCap)
        pen.setDashPattern([12.0, 8.0])
        return pen

    def _overlay_context(self, key: str) -> tuple[str, str]:
        return self._effective_display_mode_for_key(key), self._analysis_value_mode_for_key(key)

    def _visible_overlay_curves(self, key: str):
        context = self._overlay_context(key)
        return (snapshot.curves for snapshot in self._stored_overlays[key] if snapshot.context == context)

    def _capture_overlay(self, key: str) -> None:
        trace_name, curve = self._selected_curve(key)
        if trace_name is None or curve is None:
            self.statusBar().showMessage(f"No active {key} plot curve available to capture")
            return
        x_data, y_data = curve
        snapshot = _OverlaySnapshot(
            self._overlay_context(key), {trace_name: (x_data.copy(), y_data.copy())}
        )
        self._stored_overlays[key].appendleft(snapshot)
        if not self.overlay_checkbox.isChecked():
            self.overlay_checkbox.setChecked(True)
        self._refresh_current_measurement_view()
        self.statusBar().showMessage(
            f"Captured {key} overlay for {self._legend_display_name(trace_name, self._display_mode(self._display_combo_for_key(key)))} "
            f"({len(self._stored_overlays[key])} stored)"
        )

    def _capture_top_overlay(self) -> None:
        self._capture_overlay("top")

    def _capture_bottom_overlay(self) -> None:
        self._capture_overlay("bottom")

    def _clear_overlays(self) -> None:
        self._stored_overlays["top"].clear()
        self._stored_overlays["bottom"].clear()
        self._refresh_current_measurement_view()
        self.statusBar().showMessage("Cleared stored overlays")

    def _current_plot_window_panel(self, key: str) -> dict[str, object]:
        display_mode = self._display_mode(self._display_combo_for_key(key))
        value_mode = self._value_mode(self._value_combo_for_key(key))
        x_label, y_label = self._axis_label_for(display_mode, value_mode)
        curves = {
            trace_name: (np.asarray(x_data).copy(), np.asarray(y_data).copy())
            for trace_name, (x_data, y_data) in self._filter_visible_curves(
                key, self._last_plot_cache.get(key, {})
            ).items()
        }
        legend_names = {
            trace_name: self._legend_display_name(trace_name, display_mode)
            for trace_name in curves
        }
        return {
            "title": f"{key.title()} - {self._display_label_for_mode(display_mode)} / {self._value_label_for_mode(display_mode, value_mode)}",
            "curves": curves,
            "legend_names": legend_names,
            "colors": dict(self._plot_curve_colors.get(key, {})),
            "x_label": x_label,
            "y_label": y_label,
            "log_x": self._is_log_xscale(key) and not self._is_nyquist_display(key),
            "log_y": self._is_log_yscale(key) and not self._is_nyquist_display(key),
        }

    def _open_current_plot_window(self) -> None:
        panels = {
            "top": self._current_plot_window_panel("top"),
            "bottom": self._current_plot_window_panel("bottom"),
        }
        has_curves = any(panel.get("curves") for panel in panels.values())
        if not has_curves:
            QtWidgets.QMessageBox.information(
                self, "Current Plot Window", "No plotted curves are available yet."
            )
            return
        self._detached_plot_window.set_plot_data(panels)
        self._detached_plot_window.show()

    def _open_bode_plot(self) -> None:
        self._open_current_plot_window()

    def _update_plot_layout(self, layout_mode: str) -> None:
        single_mode = layout_mode == "single"
        self.bottom_plot.setVisible(not single_mode)

    def _export_data(self) -> None:
        snapshot = self.controller.snapshot()
        if snapshot.measurement is None:
            QtWidgets.QMessageBox.warning(self, "无数据", "请先至少采集一帧数据。")
            return
        path, _ = get_save_file_name(
            self,
            "导出会话",
            str(self._last_export_directory / "session"),
            "All Supported (*.json *.npz *.csv *.h5);;JSON Session (*.json);;NPZ Data (*.npz);;CSV Time Data (*.csv);;HDF5 Data (*.h5)",
        )
        if not path:
            return
        if not self._ensure_real_filesystem_path(path, operation="保存"):
            return

        export_path = Path(path)
        self._last_export_directory = export_path.parent
        suffix = export_path.suffix.lower()
        if suffix == ".npz":
            save_measurement_npz(snapshot, export_path)
        elif suffix == ".csv":
            save_measurement_csv(snapshot, export_path)
        elif suffix in {".h5", ".hdf5"}:
            save_measurement_hdf5(snapshot, export_path)
        elif suffix == ".json":
            save_session_json(snapshot, export_path)
        else:
            json_path = export_path.with_suffix(".json")
            save_session_json(snapshot, json_path)
            save_measurement_npz(snapshot, export_path.with_suffix(".npz"))
            save_measurement_csv(snapshot, export_path.with_suffix(".csv"))
            try:
                save_measurement_hdf5(snapshot, export_path.with_suffix(".h5"))
            except RuntimeError:
                pass
            export_path = json_path
        self.statusBar().showMessage(f"已导出到 {export_path}")

    def _save_session(self) -> None:
        if not self._can_save_session():
            self.statusBar().showMessage("请先停止采集，等待结束后再保存")
            return
        self._read_session_from_widgets()
        default_save_path = self._suggest_vna_save_path()
        path, selected_filter = get_save_file_name(
            self,
            "保存 VNA",
            str(default_save_path),
            "VNA Files (*.vna);;JSON Session (*.json)",
        )
        if not path:
            return
        if not self._ensure_real_filesystem_path(path, operation="保存"):
            return
        save_path = save_path_with_selected_suffix(path, selected_filter)
        if save_path.suffix.lower() == ".vna":
            condition = self._condition_for_save_path(save_path)
            self.session.notes = condition
            self.session_notes_edit.setPlainText(condition)
        snapshot = self._snapshot_with_current_display_state()
        if save_path.suffix.lower() == ".json":
            save_session_json(snapshot, save_path)
        else:
            save_legacy_vna(snapshot, save_path)
            self._write_condition_readme_for_path(save_path, snapshot.config.notes)
        self._current_source_path = save_path
        self._last_vna_directory = save_path.parent
        self._update_window_title()
        self._refresh_condition_panel()
        self.statusBar().showMessage(f"已保存会话到 {save_path}")

    def _suggest_vna_save_path(self) -> Path:
        if self._current_source_path is None:
            return self._last_vna_directory / "session.vna"
        return self._increment_trailing_number(self._current_source_path.with_suffix(".vna"))

    @staticmethod
    def _increment_trailing_number(path: Path) -> Path:
        match = re.search(r"(\d+)$", path.stem)
        if match is None:
            return path
        number_text = match.group(1)
        prefix = path.stem[: match.start(1)]
        next_number = int(number_text) + 1
        next_stem = f"{prefix}{next_number:0{len(number_text)}d}"
        return path.with_name(f"{next_stem}{path.suffix}")

    def _default_vna_path(self) -> Path:
        filename = "usb2404/default.vna" if self._hardware_backend_key() == "usb" else "default.vna"
        return resource_path(f"dsa/vna/{filename}")

    def _save_to_default_vna(self) -> Path | None:
        if not self._can_save_session():
            self.statusBar().showMessage("请先停止采集，等待结束后再保存默认配置")
            return None
        self._read_session_from_widgets()
        save_path = self._default_vna_path()
        save_path.parent.mkdir(parents=True, exist_ok=True)
        # Defaults describe the next test, independently of the last device's data.
        snapshot = SavedSession(config=self.session, measurement=MeasurementSet(
            sample_rate=self.session.acquisition.sample_rate,
            time_data={"t": np.array([], dtype=float), "channels": {}},
            spectra={"f": np.array([], dtype=float), "fft": {}, "autospectrum": {}},
            frf={}, coherence={}, cross_spectra={}, correlations={}, impulse_responses={},
            metadata={"legacy_display_state": self._capture_current_legacy_display_state()},
        ))
        save_legacy_vna(snapshot, save_path)
        if self._hardware_backend_key() == "usb":
            save_session_json(SavedSession(config=snapshot.config), save_path.with_suffix(".json"))
        self._current_source_path = save_path
        self._update_window_title()
        self.statusBar().showMessage(f"已保存默认 VNA 到 {save_path}")
        return save_path

    def _load_session(self) -> None:
        path, _ = get_open_file_name(
            self,
            "加载会话",
            str(self._last_vna_directory),
            "VNA Files (*.vna);;JSON Session (*.json)",
        )
        if not path:
            return
        if not self._ensure_real_filesystem_path(path, operation="打开"):
            return
        selected_path = Path(path)
        self._last_vna_directory = selected_path.parent
        loaded = (
            load_legacy_vna(selected_path)
            if selected_path.suffix.lower() in {".vna", ".mat"}
            else load_saved_session_json(selected_path)
        )
        self._reset_plot_display_state()
        self.controller.set_session(loaded.config)
        self.session = loaded.config
        self.controller.state.measurement = loaded.measurement
        self._current_source_path = selected_path
        self._update_window_title()
        self._load_session_to_widgets()
        if selected_path.suffix.lower() in {".vna", ".mat"}:
            self._apply_condition_from_readme_for_path(selected_path)
        else:
            self._refresh_condition_panel()
        self._apply_display_defaults_for_measurement(loaded.measurement)
        if loaded.measurement is not None:
            self._plot_measurement(loaded.measurement)
        self.statusBar().showMessage(f"已从 {path} 加载会话")

    @QtCore.Slot(object)
    def _apply_loaded_startup_session(self, imported: SavedSession) -> None:
        append_log("startup session apply: begin")
        self.statusBar().showMessage("正在加载默认设置...")
        append_log("startup session apply: reset display begin")
        self._reset_plot_display_state()
        append_log("startup session apply: reset display end")
        append_log("startup session apply: controller session begin")
        self.controller.set_session(imported.config)
        self.controller.state.measurement = imported.measurement
        self.session = imported.config
        if not (self._hardware_backend_key() == "usb" and imported.source_path == self._default_vna_path()):
            self._apply_backend_sensor_defaults()
        self._current_source_path = imported.source_path
        self._update_window_title()
        append_log("startup session apply: controller session end")
        append_log("startup session apply: widgets begin")
        self._load_session_to_widgets()
        append_log("startup session apply: widgets end")
        append_log("startup session apply: condition begin")
        if self._current_source_path is not None:
            self._apply_condition_from_readme_for_path(self._current_source_path)
        else:
            self._refresh_condition_panel()
        append_log("startup session apply: condition end")
        append_log("startup session apply: display defaults begin")
        self._apply_display_defaults_for_measurement(imported.measurement)
        append_log("startup session apply: display defaults end")
        # Default sessions are loaded during startup; avoid plotting saved data here
        # because large legacy measurement arrays can block the first UI event loop.
        append_log("startup session apply: skip initial plot")
        self.statusBar().showMessage(f"已从 {self._current_source_path} 加载默认设置")
        append_log("startup session apply: end")

    @QtCore.Slot(object)
    def _apply_device_default_result(self, imported: SavedSession) -> None:
        if self._startup_device_key != self._hardware_session_key():
            return
        if not self._startup_preserve_context:
            self._apply_loaded_startup_session(imported)
            return
        imported.config.title, imported.config.notes = self.session.title, self.session.notes
        self.session = imported.config
        measurement = self.controller.state.measurement
        self.controller.set_session(self.session)
        self.controller.state.measurement = measurement
        self._reset_plot_display_state()
        self._load_session_to_widgets()
        self._map_channels_to_selected_device()
        self._apply_netdaq_limits()
        self._apply_display_defaults_for_measurement(imported.measurement)
        self._update_window_title()
        self.statusBar().showMessage(f"已加载设备默认配置：{imported.source_path}")

    def load_startup_session_async(self, path: str | Path | None = None, *, preserve_context: bool = False) -> None:
        if self._startup_session_thread is not None:
            return
        selected_path = Path(path) if path is not None else self._default_vna_path()
        if preserve_context and not selected_path.exists():
            return
        self._startup_device_key = self._hardware_session_key()
        self._startup_preserve_context = preserve_context
        self.statusBar().showMessage("正在加载默认设置...")
        thread = QtCore.QThread(self)
        config_path = (selected_path.with_suffix(".json")
                       if selected_path == self._default_vna_path() and self._hardware_backend_key() == "usb"
                       else None)
        worker = StartupSessionWorker(selected_path, config_path=config_path)
        worker.moveToThread(thread)
        thread.started.connect(worker.run)
        worker.session_ready.connect(self._apply_device_default_result, QtCore.Qt.QueuedConnection)
        worker.skipped.connect(self.statusBar().showMessage)
        worker.error.connect(self._handle_startup_session_error)
        worker.finished.connect(thread.quit, QtCore.Qt.DirectConnection)
        worker.finished.connect(worker.deleteLater)
        thread.finished.connect(self._startup_session_finished, QtCore.Qt.QueuedConnection)
        thread.finished.connect(thread.deleteLater)
        self._startup_session_thread = thread
        self._startup_session_worker = worker
        thread.start()

    @QtCore.Slot(str)
    def _handle_startup_session_error(self, message: str) -> None:
        self.statusBar().showMessage(f"默认设置未加载：{message}")

    @QtCore.Slot()
    def _startup_session_finished(self) -> None:
        if self._startup_session_thread is not None:
            self._startup_session_thread.wait()
        self._startup_session_thread = None
        self._startup_session_worker = None
        if getattr(self, "_refresh_after_device_default", False):
            self._refresh_after_device_default = False
            self.refresh_devices_async()
        self._resume_pending_acquisition()

    def _import_legacy_vna(self) -> None:
        path, _ = get_open_file_name(
            self,
            "打开旧版 VNA",
            str(self._last_vna_directory),
            "VNA Files (*.vna);;MAT Files (*.mat)",
        )
        if not path:
            return
        if not self._ensure_real_filesystem_path(path, operation="打开"):
            return
        selected_path = Path(path)
        self._last_vna_directory = selected_path.parent
        try:
            imported = load_legacy_vna(selected_path)
        except ModuleNotFoundError as exc:
            missing = getattr(exc, "name", None) or str(exc)
            message = (
                f"打开失败：缺少依赖模块 {missing}。\n\n"
                "请在当前 Python 环境安装后重试：\n"
                "python -m pip install scipy h5py numpy"
            )
            QtWidgets.QMessageBox.critical(self, "打开 VNA 失败", message)
            self.statusBar().showMessage(f"打开失败：缺少依赖 {missing}")
            return
        except Exception as exc:
            QtWidgets.QMessageBox.critical(self, "打开 VNA 失败", f"无法打开文件：\n{selected_path}\n\n{exc}")
            self.statusBar().showMessage(f"打开失败：{exc}")
            return
        self._reset_plot_display_state()
        self.controller.set_session(imported.config)
        self.controller.state.measurement = imported.measurement
        self.session = imported.config
        self._current_source_path = selected_path
        self._update_window_title()
        self._load_session_to_widgets()
        self._apply_condition_from_readme_for_path(selected_path)
        self._apply_display_defaults_for_measurement(imported.measurement)
        if imported.measurement is not None:
            self._plot_measurement(imported.measurement)
        self.statusBar().showMessage(f"已打开旧版 VNA：{path}")

    def _confirm_close_action(self) -> str:
        box = QtWidgets.QMessageBox(self)
        box.setIcon(QtWidgets.QMessageBox.Question)
        box.setWindowTitle("关闭 Python VNA")
        box.setText("要关闭主界面吗？")
        box.setInformativeText("可以退出程序，或最小化到系统托盘保留当前状态。")
        tray_button = box.addButton("最小化到托盘", QtWidgets.QMessageBox.ActionRole)
        exit_button = box.addButton("退出程序", QtWidgets.QMessageBox.AcceptRole)
        cancel_button = box.addButton("取消", QtWidgets.QMessageBox.RejectRole)
        box.setDefaultButton(cancel_button)
        box.exec()
        clicked = box.clickedButton()
        if clicked is tray_button:
            return "tray"
        if clicked is exit_button:
            return "exit"
        return "cancel"

    def _ensure_tray_icon(self) -> QtWidgets.QSystemTrayIcon | None:
        if not QtWidgets.QSystemTrayIcon.isSystemTrayAvailable():
            return None
        if self._tray_icon is not None:
            return self._tray_icon
        icon = self.windowIcon()
        if icon.isNull():
            icon_path = resource_path("assets/python_vna_icon.ico")
            if icon_path.exists():
                icon = QtGui.QIcon(str(icon_path))
        tray = QtWidgets.QSystemTrayIcon(icon, self)
        tray.setToolTip(self.windowTitle() or "Python VNA")
        menu = QtWidgets.QMenu(self)
        show_action = menu.addAction("显示主界面")
        exit_action = menu.addAction("退出程序")
        show_action.triggered.connect(self._restore_from_tray)
        exit_action.triggered.connect(self._exit_from_tray)
        tray.setContextMenu(menu)
        tray.activated.connect(self._handle_tray_activated)
        self._tray_icon = tray
        return tray

    def _minimize_to_tray(self) -> None:
        tray = self._ensure_tray_icon()
        if tray is None:
            self.showMinimized()
            self.statusBar().showMessage("系统托盘不可用，已最小化窗口")
            return
        tray.show()
        self.hide()
        tray.showMessage(
            "Python VNA",
            "程序仍在运行，双击托盘图标可恢复主界面。",
            QtWidgets.QSystemTrayIcon.Information,
            2500,
        )

    def _restore_from_tray(self) -> None:
        self.showNormal()
        self.raise_()
        self.activateWindow()

    def _exit_from_tray(self) -> None:
        self._close_confirmed = True
        if self._tray_icon is not None:
            self._tray_icon.hide()
        self.close()

    def _handle_tray_activated(self, reason) -> None:
        if reason in {
            QtWidgets.QSystemTrayIcon.Trigger,
            QtWidgets.QSystemTrayIcon.DoubleClick,
        }:
            self._restore_from_tray()

    def closeEvent(self, event) -> None:  # noqa: N802 - Qt API
        if self._update_exit_requested:
            self._close_confirmed = True
        if not self._close_confirmed and self.isVisible():
            action = self._confirm_close_action()
            if action == "cancel":
                event.ignore()
                return
            if action == "tray":
                event.ignore()
                self._minimize_to_tray()
                return
            self._close_confirmed = True
        self._device_poll_timer.stop()
        self._pending_acquisition_request = None
        try:
            if self._recording_worker is not None:
                if self._recording_stop_event is not None:
                    self._recording_stop_event.set()
            if self._recording_thread is not None:
                self._recording_thread.quit()
                if not self._recording_thread.wait(1500):
                    event.ignore()
                    self.statusBar().showMessage("Waiting for continuous recording to stop")
                    return
            if self._acquisition_worker is not None:
                if self._acquisition_stop_event is not None:
                    self._acquisition_stop_event.set()
            if self._acquisition_thread is not None:
                self._acquisition_thread.quit()
                if not self._acquisition_thread.wait(1500):
                    event.ignore()
                    self.statusBar().showMessage("Waiting for acquisition to stop")
                    return
            if self._device_refresh_thread is not None:
                self._device_refresh_thread.quit()
                if not self._device_refresh_thread.wait(1500):
                    event.ignore()
                    self.statusBar().showMessage("Waiting for device refresh to finish")
                    return
            if self._startup_session_thread is not None:
                self._startup_session_thread.quit()
                if not self._startup_session_thread.wait(1500):
                    event.ignore()
                    self.statusBar().showMessage("Waiting for default setup to finish")
                    return
            if self._acquisition_thread is None and self._recording_thread is None:
                try:
                    self.controller.stop()
                except Exception as exc:
                    append_log(f"main window stop failed during close: {exc!r}")
            self.controller.close()
        except Exception as exc:
            append_log(f"main window close cleanup failed: {exc!r}")
            self.statusBar().showMessage(f"关闭失败，资源尚未释放：{exc}")
            event.ignore()
            return
        if hasattr(self, "_detached_plot_window"):
            self._detached_plot_window.close()
        if self._tray_icon is not None:
            self._tray_icon.hide()
        super().closeEvent(event)
