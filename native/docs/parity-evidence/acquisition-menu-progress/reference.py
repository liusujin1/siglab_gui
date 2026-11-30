import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

from PySide6 import QtWidgets
from python_vna.controller import VnaController
from python_vna.daq.simulated import SimulatedDaqBackend
from python_vna.storage import default_session_config
from python_vna.ui.main_window import MainWindow


def acquisition_menu_progress(case: int) -> str:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    with TemporaryDirectory() as directory, patch.dict(os.environ, {
        "PYTHON_VNA_UI_SETTINGS": str(Path(directory) / "settings.json"),
    }):
        session = default_session_config()
        controller = VnaController(SimulatedDaqBackend(), session)
        window = MainWindow(controller, session)
        try:
            if case == 9:
                controller.backend = type("ReplayBackend", (), {})()
                window._apply_netdaq_limits()
                with patch.object(window, "_open_setup_page_dialog") as opened:
                    window.setup_action.trigger()
                return f"{int(opened.called)}:{int(window.exc_enable.isEnabled())}"
            if case not in (0, 10):
                target = 0 if case == 8 else 6
                window._update_average_progress(0, target, state="等待采集")
            if case in (2, 5):
                window._handle_acquisition_status("等待触发")
            if case in (3, 4, 6, 7, 11):
                measurement = SimpleNamespace(metadata={
                    "averaging_enabled": True,
                    "average_count": 6 if case == 7 else 2,
                    "average_target": 6,
                    "rejected": case == 4,
                    "smart_hit_state": "pending" if case == 11 else "",
                })
                window._handle_worker_measurement(measurement)
                window._pending_measurement = None
            if case == 5:
                window._acquisition_worker = object()
                window._stop_acquisition()
            if case in (6, 7, 8):
                window._acquisition_thread_finished()
            if case == 12:
                with patch.object(QtWidgets.QMessageBox, "critical"):
                    window._handle_worker_error("test error")
            return "" if window.average_progress.isHidden() else window.average_progress.format()
        finally:
            window.deleteLater()
            app.sendPostedEvents()
            app.processEvents()
