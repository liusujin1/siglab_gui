import os
from pathlib import Path

from PySide6.QtWidgets import QApplication

from python_vna.diagnostic.shell import DiagnosticMainWindow


def selected_axis_range(width: int, height: int, axis: str) -> str:
    app = QApplication.instance() or QApplication([])
    window = DiagnosticMainWindow(startup_paths=[Path(os.environ["VNA_REFERENCE_SAMPLE"])])
    try:
        window.resize(width, height)
        window.show()
        for _ in range(6):
            app.processEvents()
        page = window.analysis_page
        if axis != "empty_time":
            page.series_list.item(0).setSelected(True)
        if axis in {"coherence_y", "coherence_fit_y"}:
            page.series_list.item(1).setSelected(True)
            page.main_mode_combos[2].setCurrentText("Coherence")
        for _ in range(6):
            app.processEvents()
        plot_index, range_index = {
            "empty_time": (0, 0),
            "time_x": (0, 0),
            "psd_x": (1, 0),
            "coherence_y": (2, 1),
            "coherence_fit_y": (2, 1),
        }[axis]
        plot = page.main_plots[plot_index]
        if axis == "coherence_fit_y":
            page._auto_scale_current_plot(plot)
        lo, hi = plot.viewRange()[range_index]
        return f"{lo:.9f},{hi:.9f}"
    finally:
        window.close()
        window.deleteLater()
        app.processEvents()
