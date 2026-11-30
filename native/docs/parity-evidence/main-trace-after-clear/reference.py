from pathlib import Path
import os

from PySide6.QtWidgets import QApplication

from python_vna.diagnostic.shell import DiagnosticMainWindow


def main_trace_after_clear(width: int, height: int) -> str:
    app = QApplication.instance() or QApplication([])
    window = DiagnosticMainWindow()
    window.resize(width, height)
    window.show()
    try:
        page = window.analysis_page
        page._load_path(Path(os.environ["VNA_REFERENCE_SAMPLE"]))
        app.processEvents()
        page.series_list.clearSelection()
        page.series_list.item(0).setSelected(True)

        def counts():
            return [len(page._plot_curves[plot]) for plot in page.main_plots]

        page._clear_plots()
        page.main_mode_combos[0].setCurrentText("CumPSD")
        with_selection = counts()
        page.series_list.clearSelection()
        page._clear_plots()
        page.main_mode_combos[0].setCurrentText("Time")
        return f"{with_selection}/{counts()}"
    finally:
        window.close()
        window.deleteLater()
