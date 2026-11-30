from pathlib import Path
from tempfile import TemporaryDirectory

from PySide6 import QtCore, QtTest, QtWidgets

from python_vna.diagnostic.pages import TraceAnalysisPage


def trace_hold(width: int, height: int) -> str:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    page = TraceAnalysisPage()
    page.resize(width, height)
    page.show()
    try:
        with TemporaryDirectory() as directory:
            ide = Path(directory) / "ide.txt"
            ide.write_text("Time\tACC_1\n0\t1\n0.01\t2\n", encoding="ascii")
            page.load_paths([ide])
            page.hac_plot_mode_combo.setCurrentIndex(1)
            toggle = page.hold_check
            bar = page.tabs.tabBar()
            QtTest.QTest.mouseClick(toggle, QtCore.Qt.LeftButton)
            before = toggle.isChecked()
            for tab in (page.hac_tab, page.ide_tab):
                QtTest.QTest.mouseClick(
                    bar,
                    QtCore.Qt.LeftButton,
                    pos=bar.tabRect(page.tabs.indexOf(tab)).center(),
                )
                app.processEvents()
                if tab is page.hac_tab:
                    QtTest.QTest.mouseClick(toggle, QtCore.Qt.LeftButton)
                    in_subplots = toggle.isChecked()
            back = toggle.isChecked()
            QtTest.QTest.mouseClick(toggle, QtCore.Qt.LeftButton)
            return ",".join(str(value).lower() for value in (before, in_subplots, back, toggle.isChecked()))
    finally:
        page.close()
        page.deleteLater()
