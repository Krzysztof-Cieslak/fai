"""Verify the offline source closure of the tools in the self-built compiler."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[2]
SOURCES = (ROOT / "compiler/src/vendor", ROOT / "compiler/host/vendor")


def pinned_sources():
    for source in SOURCES:
        pins = source.parent.parent / "vendor.json" if source.parent.name == "src" else source.with_suffix(".json")
        for name, pin in json.loads(pins.read_bytes()).items():
            for filename, digest in pin["files"].items():
                yield source / name / filename, (pin["commit"], digest)


def local_names(path, data, *, original):
    """Use the same local JSON modules and avoid shadowing Prelude.compare."""
    if path.name in ("TomlScalar.fai", "TomlEncode.fai"):
        header = f"module {path.stem}\n\n".encode()
        dependency = b"JsonNumber" if path.stem == "TomlScalar" else b"Json"
        upstream = header + b"import json." + dependency + b"\n\n"
        return data.replace(header, upstream, 1) if original else data.replace(upstream, header, 1)
    if path.parent.name != "semver":
        return data
    for name in (b"Semver.compare ", b"public compare :", b"let compare left", b"= compare left"):
        local = name.replace(b"compare", b"compareVersions")
        data = data.replace(local, name) if original else data.replace(name, local)
    return data


def restore():
    """Explicit maintainer operation. No Git or package checkout is needed in CI."""
    for path, (commit, digest) in pinned_sources():
        name = path.parent.name
        data = subprocess.check_output(
            ["git", "show", f"{commit}:packages/{name}/src/{path.name}"], cwd=ROOT)
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f"wrong source for {path}")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(local_names(path, data, original=False))


class ToolSources(unittest.TestCase):
    def test_offline_sources_are_the_pinned_release_files(self):
        expected = dict(pinned_sources())
        self.assertEqual({path for source in SOURCES for path in source.rglob("*") if path.is_file()}, expected.keys())
        for path, (_, digest) in expected.items():
            with self.subTest(source=path.name):
                local = path.read_bytes().replace(b"\r\n", b"\n")
                upstream = local_names(path, local, original=True)
                self.assertEqual(hashlib.sha256(upstream).hexdigest(), digest)
                self.assertEqual(local_names(path, upstream, original=False), local)


if __name__ == "__main__":
    if sys.argv[1:] == ["--restore"]:
        restore()
    else:
        unittest.main()
