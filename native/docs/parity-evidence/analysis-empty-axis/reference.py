import os
from pathlib import Path

from PySide6.QtGui import QImage, QPainter
from PySide6.QtWidgets import QApplication

from python_vna.diagnostic.shell import DiagnosticMainWindow


def empty_main_vertical_ticks(width: int, height: int) -> str:
    app = QApplication.instance() or QApplication([])
    window = DiagnosticMainWindow(startup_paths=[Path(os.environ["VNA_REFERENCE_SAMPLE"])])
    try:
        window.resize(width, height)
        window.show()
        for _ in range(4):
            app.processEvents()
        plot = window.analysis_page.main_plots[0]
        plot.grab()
        image = QImage(500, 500, QImage.Format.Format_ARGB32)
        painter = QPainter(image)
        try:
            _, _, labels = plot.getAxis("left").generateDrawSpecs(painter)
            return ",".join(text for _, _, text in labels)
        finally:
            painter.end()
    finally:
        window.close()
        window.deleteLater()
