"""Verify the offline source closure of the tools in the self-built compiler."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[2]
SOURCES = ROOT / "compiler/src/vendor"
PINS = json.loads((ROOT / "compiler/vendor.json").read_text(encoding="utf-8"))


def pinned_sources():
    for name, pin in PINS.items():
        for filename, digest in pin["files"].items():
            yield SOURCES / name / filename, digest


def restore():
    """Explicit maintainer operation. No Git or package checkout is needed in CI."""
    for path, digest in pinned_sources():
        name = path.parent.name
        commit = PINS[name]["commit"]
        data = subprocess.check_output(
            ["git", "show", f"{commit}:packages/{name}/src/{path.name}"], cwd=ROOT)
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f"wrong source for {path}")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)


class ToolSources(unittest.TestCase):
    def test_offline_sources_are_the_pinned_release_files(self):
        actual = {path: hashlib.sha256(path.read_bytes().replace(b"\r\n", b"\n")).hexdigest()
                  for path in SOURCES.rglob("*") if path.is_file()}
        self.assertEqual(actual, dict(pinned_sources()))


if __name__ == "__main__":
    if sys.argv[1:] == ["--restore"]:
        restore()
    else:
        unittest.main()
