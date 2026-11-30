import csv
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from PySide6 import QtCore, QtTest, QtWidgets
from python_vna.diagnostic.pages import VibrationAnalysisPage


def host_file_workflow(case: int) -> str:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    with TemporaryDirectory() as temp:
        root = Path(temp)
        directory = root / "采集"
        directory.mkdir()
        export = root / "导出"
        export.mkdir()
        is_log = case >= 10
        paths = [directory / f"{name}.csv" for name in "abc"]
        for i, path in enumerate(paths):
            if is_log:
                contents = f"Time,ACC_X,ACC_Y\n0,{i+1},10\n1,{i+4},20\n"
            else:
                contents = f"A_X,A_Y,B_X,B_Y\n1,{i+1},2,10\n2,{i+4},4,20\n"
            path.write_text(contents, encoding="utf-8")

        page = VibrationAnalysisPage()
        page.resize(960, 600)
        page.show()
        app.processEvents()
        try:
            page.load_paths(paths)
            plot = page.log_plot if is_log else page.frequency_plot
            files = page.file_list
            key = QtCore.Qt.Key
            mods = QtCore.Qt.KeyboardModifier
            step = case % 10
            if step >= 1:
                page.plot_button.click()
                files.setFocus()
            if step in (2, 3, 4, 5, 6):
                QtTest.QTest.keyClick(files, key.Key_Down, mods.ShiftModifier)
            if step in (3, 4, 5):
                QtTest.QTest.keyClick(files, key.Key_Down, mods.ControlModifier)
            if step in (4, 5):
                QtTest.QTest.keyClick(files, key.Key_Space, mods.ControlModifier)
            if step in (5, 6):
                page.delete_button.click()
            if step == 7:
                QtTest.QTest.keyClick(files, key.Key_A, mods.ControlModifier)
                page.delete_button.click()
            if step == 8:
                QtTest.QTest.keyClick(files, key.Key_A, mods.ControlModifier)
                page.delete_button.click()
                page.clear_button.click()
            if step == 9:
                page.load_paths([root / "missing.csv"])

            directories = []
            csv_rows = []
            if page._plot_curves[plot]:
                path = export / "结果.csv"
                for reply in ((str(path), "CSV 文件 (*.csv)"), ("", "")):
                    with patch.object(QtWidgets.QFileDialog, "getSaveFileName", return_value=reply) as dialog:
                        page.export_button.click()
                    suggestion = Path(dialog.call_args.args[2])
                    directories.append(suggestion.relative_to(root).as_posix())
                with path.open(encoding="utf-8", newline="") as file:
                    reader = csv.reader(file)
                    csv_rows = [next(reader), *[[float(cell) if cell else None for cell in row] for row in reader]]
            return json.dumps({
                "current": files.currentItem().text() if files.currentItem() else "",
                "selected": sorted(item.text() for item in files.selectedItems()),
                "files": [files.item(row).text() for row in range(files.count())],
                "suggestions": directories,
                "csv": csv_rows,
            }, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        finally:
            page.close()
            page.deleteLater()
