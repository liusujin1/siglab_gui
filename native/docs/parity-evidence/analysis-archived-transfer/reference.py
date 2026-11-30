import os
from pathlib import Path

from PySide6.QtGui import QImage, QPainter
from PySide6.QtWidgets import QApplication

from python_vna.diagnostic.shell import DiagnosticMainWindow


def archived_transfer(width: int, height: int, selection: str) -> str:
    app = QApplication.instance() or QApplication([])
    window = DiagnosticMainWindow(startup_paths=[Path(os.environ["VNA_REFERENCE_SAMPLE"])])
    try:
        window.resize(width, height)
        window.show()
        for _ in range(6):
            app.processEvents()
        page = window.analysis_page
        for row in {"response": (1,), "pair": (0, 1), "responses": (1, 2)}[selection]:
            page.series_list.item(row).setSelected(True)
        for _ in range(6):
            app.processEvents()

        plot = page.main_plots[2]
        plot.grab()
        curves = "|".join(
            f"{name}:{len(x)}:{x[0]:.9f}:{y[0]:.9f}"
            for name, (x, y) in page._plot_curves[plot].items()
        )
        bounds = ",".join(f"{value:.9f}" for axis in plot.viewRange() for value in axis)
        image = QImage(500, 500, QImage.Format.Format_ARGB32)
        painter = QPainter(image)
        try:
            ticks = "|".join(
                ",".join(sorted(text for _, _, text in plot.getAxis(axis).generateDrawSpecs(painter)[2] if text))
                for axis in ("bottom", "left")
            )
        finally:
            painter.end()
        return f"{curves};{bounds};{ticks}"
    finally:
        window.close()
        window.deleteLater()
        app.processEvents()
