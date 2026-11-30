from PySide6 import QtCore, QtTest, QtWidgets

from python_vna.diagnostic.shell import DiagnosticMainWindow


def analysis_navigation(step: int) -> str:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    window = DiagnosticMainWindow()
    window.resize(960, 600)
    window.show()
    app.processEvents()
    try:
        rows = window.nav_list
        QtTest.QTest.mouseClick(
            rows.viewport(), QtCore.Qt.MouseButton.LeftButton,
            pos=rows.visualItemRect(rows.item(0)).center(),
        )
        keys = QtCore.Qt.Key
        for key in (keys.Key_Up, keys.Key_Down, keys.Key_Down, keys.Key_End,
                    keys.Key_Down, keys.Key_Up, keys.Key_Home)[:step]:
            QtTest.QTest.keyClick(rows, key)
        assert rows.currentRow() == window.stack.currentIndex()
        return str(window.stack.currentIndex())
    finally:
        window.close()
        window.deleteLater()
