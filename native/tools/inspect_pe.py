"""Development check; pefile comes from the existing PyInstaller environment."""
from __future__ import annotations

import argparse
import json
from pathlib import Path

import pefile


def inspect(directory: Path) -> dict:
    results = {}
    for name in ("PythonVNATest.exe", "VIanalysis.exe"):
        path = directory / name
        pe = pefile.PE(str(path))
        imports = sorted(entry.dll.decode("ascii") for entry in pe.DIRECTORY_ENTRY_IMPORT)
        disallowed = ("python", "pyside", "qt6", "vcruntime", "msvcp", "ucrtbase", "api-ms-win-crt")
        assert not any(dll.lower().startswith(disallowed) for dll in imports), imports
        assert pe.FILE_HEADER.Machine == 0x8664, "Expected x64"
        subsystem = [
            pe.OPTIONAL_HEADER.MajorSubsystemVersion,
            pe.OPTIONAL_HEADER.MinorSubsystemVersion,
        ]
        assert subsystem == [6, 1], subsystem
        resources = {entry.id for entry in pe.DIRECTORY_ENTRY_RESOURCE.entries}
        assert 3 in resources, "Missing icon resource"
        assert 16 in resources, "Missing version resource"
        results[name] = {
            "bytes": path.stat().st_size,
            "machine": hex(pe.FILE_HEADER.Machine),
            "subsystem_version": subsystem,
            "imported_dlls": imports,
            "has_icon_resource": 3 in resources,
            "has_version_resource": 16 in resources,
            "win7_runtime_verified": False,
        }
        pe.close()
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    result = inspect(args.directory)
    text = json.dumps(result, indent=2) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text, encoding="utf-8")
    print(text)
