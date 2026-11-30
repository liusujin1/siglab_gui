import json
from pathlib import Path
from tempfile import TemporaryDirectory

from PySide6 import QtCore, QtTest, QtWidgets
from python_vna.diagnostic.pages import VibrationAnalysisPage


def host_channel_keys(extension: str) -> str:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    with TemporaryDirectory() as directory:
        is_log = extension == "dat"
        path = Path(directory) / f"input.{extension}"
        if is_log:
            path.write_text(
                "Time SN_PS_H1(um) SN_PS_H2(um) SN_PS_H3(um)\n"
                "2026-11-18 09:00:00 1 10 100\n2026-11-18 09:00:01 2 20 200\n",
                encoding="utf-8",
            )
        else:
            path.write_text(
                "A_X,A_Y,B_X,B_Y,C_X,C_Y\n1,10,2,20,3,30\n4,40,5,50,6,60\n",
                encoding="utf-8",
            )
        page = VibrationAnalysisPage()
        page.resize(960, 600)
        page.show()
        try:
            page.load_paths([path])
            channels = page.log_channel_list if is_log else page.frequency_pair_list
            plot = page.log_plot if is_log else page.frequency_plot
            channels.setFocus()
            app.processEvents()
            key, mod = QtCore.Qt.Key, QtCore.Qt.KeyboardModifier
            curves = []
            for code, modifiers in [
                (key.Key_End, mod.NoModifier),
                (key.Key_Up, mod.ShiftModifier),
                (key.Key_Up, mod.ControlModifier),
                (key.Key_Space, mod.ControlModifier),
                (key.Key_Home, mod.NoModifier),
                (key.Key_End, mod.NoModifier),
                (key.Key_A, mod.ControlModifier),
            ]:
                QtTest.QTest.keyClick(channels, code, modifiers)
                curves.append(list(page._plot_curves[plot]))
            return json.dumps(curves, ensure_ascii=False, separators=(",", ":"))
        finally:
            page.close()
            page.deleteLater()
