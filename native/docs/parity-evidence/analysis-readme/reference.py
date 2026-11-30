import os
from pathlib import Path
from shutil import copyfile
from tempfile import TemporaryDirectory

from PySide6.QtWidgets import QApplication

from python_vna.diagnostic.shell import DiagnosticMainWindow


def readme_panel(width: int, height: int) -> str:
    app = QApplication.instance() or QApplication([])
    with TemporaryDirectory() as temporary:
        directory = Path(temporary)
        sample = directory / ("长文件名" * 12 + "004.vna")
        copyfile(os.environ["VNA_REFERENCE_SAMPLE"], sample)
        body = "004: 工况 A\n" + "中文记录" * 36 + "a" * 90 + "\n" + "短行\n" * 50
        (directory / "readme.txt").write_text(body, encoding="utf-8")
        window = DiagnosticMainWindow()
        try:
            window.resize(width, height)
            window.show()
            page = window.analysis_page
            page._load_path(sample)
            app.processEvents()
            closed = page.content_splitter.sizes()
            page.show_readme_button.click()
            app.processEvents()
            opened = page.content_splitter.sizes()
            preview = page.readme_panel_preview
            preview.selectAll()
            preview.copy()
            wrapped = preview.document().begin().next().layout().lineCount() > 1
            copied = preview.isReadOnly() and app.clipboard().text() == body
            page.show_readme_button.click()
            app.processEvents()
            restored = opened[0] > 0 and page.content_splitter.sizes() == closed
            return "/".join([
                "wrapped" if wrapped else "unwrapped",
                "copied" if copied else "uncopied",
                "restored" if restored else "changed",
            ])
        finally:
            window.close()
            window.deleteLater()
