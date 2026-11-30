import numpy as np
from PySide6 import QtWidgets

from python_vna.diagnostic.pages import TraceAnalysisPage


def diagnostic_phase(width: int, height: int) -> str:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    page = TraceAnalysisPage()
    page.resize(width, height)
    page.show()
    try:
        source = page.ide_trans_phase_plot
        x = np.arange(1, 1024, dtype=float) / 4
        y = np.full(x.size, 45.0)
        page._plot_curves[source]["Response / Excitation"] = (x, y)
        page._log_modes[source] = (True, False)
        page._open_plot_window(source, "Phase")
        app.processEvents()
        window = page._plot_windows[-1]
        plot = window.findChild(type(source))
        return ",".join(f"{value:.9f}" for axis in plot.viewRange() for value in axis)
    finally:
        page.close()
        page.deleteLater()
