import json

import numpy as np
from PySide6 import QtCore, QtWidgets

from python_vna.diagnostic.data import CurvePair
from python_vna.diagnostic.pages import VibrationAnalysisPage


def _prepare_page(case: int):
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    page = VibrationAnalysisPage()
    page.resize(960, 600)
    page.show()
    plot = page.log_plot
    subplots, step = divmod(case, 5)
    selection = np.array([2.0, 3.0, 4.0, 5.0])
    curves = [
        CurvePair("first", selection, np.array([1.0, np.nan, 3.125, 4.0]),
                  point_times=np.array(["08:00:02", "08:00:03", "08:00:04", ""])),
        CurvePair("second", selection, np.array([101.0, 102.0, 103.0, 104.0]),
                  point_times=np.array(["09:00:02", "09:00:03", "09:00:04", "09:00:05"])),
    ]
    page._plot_curves_on_widget(
        plot, curves[:1] if step == 4 else curves,
        title="Log", x_label="Sample", y_label="Value", subplots=bool(subplots),
    )
    view = plot.getViewBox()
    view.setRange(xRange=(1.0, 6.0), yRange=(0.0, 2.5 if subplots else 110.0), padding=0)
    app.processEvents()
    series = page._plot_curves[plot]
    trace = "second" if step == 2 else "first"
    x, y = 2.0, float(series[trace][1][0])
    if step == 3:
        x, y = 3.0, float(series["first"][1][1])
    return app, page, plot, view, series, step, x, y


def _drag_target(view, series, step):
    view.setXRange(1.5, 5.5, padding=0)
    x = 5.0 if step == 1 else 4.0
    target_trace = "first" if step in (2, 4) else "second"
    target_x, target_y = series[target_trace]
    y = float(target_y[np.flatnonzero(target_x == x)[0]])
    return view.mapViewToScene(QtCore.QPointF(x, y))


def host_log_data_tip(case: int) -> str:
    app, page, plot, view, series, step, x, y = _prepare_page(case)
    try:
        page._active_trace[plot] = page._nearest_trace_name(plot, x, y)
        assert page._place_data_tip(plot, x, y)
        tip = page._data_tip_items[plot][0]
        labels = [tip["text"].toPlainText()]
        if step in (1, 2, 4):
            assert page._drag_data_tip_to_scene_pos(plot, tip, _drag_target(view, series, step))
            labels.append(tip["text"].toPlainText())
        return json.dumps(labels, ensure_ascii=False, separators=(",", ":"))
    finally:
        page.close()
        page.deleteLater()


def host_log_cursor(case: int) -> str:
    app, page, plot, view, series, step, x, y = _prepare_page(case)
    try:
        page._toggle_cursor_readout(False)
        items = page._cursor_items[plot]
        assert all(not item.isVisible() for item in items.values())
        page._active_trace[plot] = page._nearest_trace_name(plot, x, y)
        snapped = page._nearest_curve_point_2d(plot, x, y)
        assert page._set_cursor_position(plot, *snapped)
        assert all(item.isVisible() for item in items.values())
        assert items["line"].pen.widthF() == 1.4
        assert items["point"].opts["symbol"] == "+"
        labels = [items["text"].toPlainText()]
        if step in (1, 2, 4):
            assert page._move_cursor_from_scene_pos(plot, _drag_target(view, series, step))
            labels.append(items["text"].toPlainText())
        page._toggle_cursor_readout(False)
        assert all(not item.isVisible() for item in items.values())
        return json.dumps(labels, ensure_ascii=False, separators=(",", ":"))
    finally:
        page.close()
        page.deleteLater()
