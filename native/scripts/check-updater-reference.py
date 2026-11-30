"""Compare Rust updater manifest selection and apply behavior against Python 3.2.41."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import zipfile

from python_vna import update_client, updater


def make_zip(path: Path, entries: dict[str, bytes]) -> str:
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for name, data in entries.items():
            zf.writestr(name, data)
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_rust_select(checker: Path, payload: dict, root: Path) -> dict:
    inp = root / "select-in.json"
    out = root / "select-out.json"
    inp.write_text(json.dumps(payload), encoding="utf-8")
    subprocess.run(
        [str(checker), "--select-update", str(inp), "--output", str(out), "--no-dialog"],
        check=True,
        capture_output=True,
        timeout=30,
    )
    return json.loads(out.read_text(encoding="utf-8"))


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    parser.add_argument("--updater", type=Path, required=True)
    args = parser.parse_args()
    checker = args.checker.resolve()
    rust_updater = args.updater.resolve()
    checks = 0

    with tempfile.TemporaryDirectory(prefix="vna-updater-ref-") as tmp:
        root = Path(tmp)
        manifest = {
            "latest": "3.2.5",
            "full": {
                "url": "PythonVNA_Suite_v3.2.5.zip",
                "sha256": "f" * 64,
                "size": 123456,
                "archive_type": "zip",
            },
            "updates": [
                {
                    "from": "3.2.4",
                    "to": "3.2.5",
                    "url": "PythonVNA_Update_v3.2.4_to_v3.2.5.zip",
                    "sha256": "a" * 64,
                    "size": 4567,
                    "archive_type": "zip",
                }
            ],
        }
        cases = [
            ("3.2.4", "https://nas.example.com/vna/manifest.json", True),
            ("3.2.1", "https://nas.example.com/vna/manifest.json", True),
            ("3.2.1", "https://nas.example.com/vna/manifest.json", False),
            ("3.2.5", "https://nas.example.com/vna/manifest.json", True),
            ("3.3.0", "https://nas.example.com/vna/manifest.json", True),
        ]
        for current, url, allow_full in cases:
            py_dec = update_client.select_update(
                manifest, current_version=current, manifest_url=url, allow_full=allow_full
            )
            rs_dec = run_rust_select(
                checker,
                {
                    "manifest": manifest,
                    "current_version": current,
                    "manifest_url": url,
                    "allow_full": allow_full,
                },
                root,
            )
            assert rs_dec["available"] == py_dec.available
            assert rs_dec["current_version"] == py_dec.current_version
            assert rs_dec["latest_version"] == py_dec.latest_version
            if py_dec.package is None:
                assert rs_dec["package"] is None
            else:
                assert rs_dec["package"]["kind"] == py_dec.package.kind
                assert rs_dec["package"]["url"] == py_dec.package.url
                assert rs_dec["package"]["sha256"] == py_dec.package.sha256
                assert rs_dec["package"]["archive_type"] == py_dec.package.archive_type
                assert rs_dec["package"]["size"] == py_dec.package.size
            checks += 1

        # Cross-version full ZIP + UPDATE_REMOVED_FILES.txt parity between Python updater and Rust PythonVNAUpdater.exe
        full_zip = root / "full.zip"
        full_sha = make_zip(
            full_zip,
            {
                "PythonVNA_Suite_v3.2.5/VERSION.txt": b"3.2.5",
                "PythonVNA_Suite_v3.2.5/UPDATE_REMOVED_FILES.txt": b"old.txt\n",
                "PythonVNA_Suite_v3.2.5/UPDATE_INFO.txt": b"meta",
                "PythonVNA_Suite_v3.2.5/sub/data.txt": b"payload",
            },
        )
        m_file = root / "manifest.json"
        m_file.write_text(
            json.dumps(
                {
                    "latest": "3.2.5",
                    "full": {
                        "url": full_zip.as_uri(),
                        "sha256": full_sha,
                        "size": full_zip.stat().st_size,
                        "archive_type": "zip",
                    },
                }
            ),
            encoding="utf-8",
        )

        py_target = root / "py_target"
        rs_target = root / "rs_target"
        for d in (py_target, rs_target):
            d.mkdir()
            (d / "VERSION.txt").write_text("3.2.1", encoding="utf-8")
            (d / "old.txt").write_text("remove", encoding="utf-8")

        # Run Python updater (headless without Qt)
        orig_qt = updater.QtWidgets
        try:
            updater.QtWidgets = None
            rc_py = updater.main(
                [
                    "--manifest-url",
                    m_file.as_uri(),
                    "--current-version",
                    "3.2.1",
                    "--target-dir",
                    str(py_target),
                    "--wait-seconds",
                    "0",
                ]
            )
        finally:
            updater.QtWidgets = orig_qt
        assert rc_py == 0

        rc_rs = subprocess.run(
            [
                str(rust_updater),
                "--manifest-url",
                m_file.as_uri(),
                "--current-version",
                "3.2.1",
                "--target-dir",
                str(rs_target),
                "--wait-seconds",
                "0",
                "--no-dialog",
            ],
            capture_output=True,
            timeout=30,
        ).returncode
        assert rc_rs == 0

        def tree_snapshot(base: Path) -> dict[str, bytes]:
            snap = {}
            for p in sorted(base.rglob("*")):
                if p.is_file() and p.name != "UPDATE_LOG.txt":
                    snap[p.relative_to(base).as_posix()] = p.read_bytes()
            return snap

        assert tree_snapshot(rs_target) == tree_snapshot(py_target)
        assert not (rs_target / "old.txt").exists()
        assert not (rs_target / "UPDATE_INFO.txt").exists()
        assert (rs_target / "sub" / "data.txt").read_bytes() == b"payload"
        checks += 1

        # Verify identical rejection on SHA256 mismatch
        bad_manifest = root / "bad_manifest.json"
        bad_manifest.write_text(
            json.dumps(
                {
                    "latest": "3.2.6",
                    "full": {
                        "url": full_zip.as_uri(),
                        "sha256": "0" * 64,
                        "size": full_zip.stat().st_size,
                        "archive_type": "zip",
                    },
                }
            ),
            encoding="utf-8",
        )
        rc_bad = subprocess.run(
            [
                str(rust_updater),
                "--manifest-url",
                bad_manifest.as_uri(),
                "--current-version",
                "3.2.5",
                "--target-dir",
                str(rs_target),
                "--wait-seconds",
                "0",
                "--no-dialog",
            ],
            capture_output=True,
            timeout=30,
        ).returncode
        assert rc_bad == 1
        assert (rs_target / "VERSION.txt").read_text(encoding="utf-8") == "3.2.5"
        checks += 1

    print(f"{checks} updater manifest/cross-version/rollback reference checks passed.")


if __name__ == "__main__":
    main()
