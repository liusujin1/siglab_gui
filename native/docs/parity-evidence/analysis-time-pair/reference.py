from pathlib import Path
from tempfile import TemporaryDirectory

from PySide6.QtWidgets import QApplication

from python_vna.diagnostic.shell import DiagnosticMainWindow


def time_pair(width: int, height: int) -> str:
    app = QApplication.instance() or QApplication([])
    with TemporaryDirectory() as directory:
        path = Path(directory) / "time-pair.csv"
        with path.open("w", encoding="utf-8") as output:
            output.write("Time,Ref,Resp\n")
            for index in range(256):
                reference = index * index % 173 - 86
                response = 2 * reference + index * 17 % 31 - 15
                output.write(f"{index / 256},{reference},{response}\n")
        window = DiagnosticMainWindow()
        try:
            window.resize(width, height)
            window.show()
            page = window.analysis_page
            page._load_paths([path], import_kind="time")
            for index in (1, 0):
                page.series_list.item(index).setSelected(True)
            for _ in range(6):
                app.processEvents()
            plot = page.main_plots[2]
            plot.grab()
            ((label, (frequency, amplitude)),) = page._plot_curves[plot].items()
            bounds = ",".join(f"{value:.6f}" for axis in plot.viewRange() for value in axis)
            points = "|".join(f"{x:.6f},{y:.6f}" for x, y in zip(frequency, amplitude))
            return f"{label};{bounds};{points}"
        finally:
            window.close()
            window.deleteLater()
            app.processEvents()
