#!/usr/bin/env python3
"""Build standalone Fai tools with the installed SDK and pinned local sources."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SUFFIX = ".exe" if os.name == "nt" else ""


def sources(root, name):
    compiler = root / "compiler"
    host = compiler / "host"
    folders = [compiler / "src/vendor/json", compiler / "src/vendor/semver",
               host / "vendor", host / "src", host / name]
    yield from (path for folder in folders for path in sorted(folder.rglob("*.fai")))
    for module in ("ToolWire", "ToolData"):
        yield compiler / f"src/tooling/{module}.fai"


def stage(root, name, project, *, tests=False):
    """Compose one private package, sharing the compiler's exact vendored modules."""
    host = root / "compiler/host"
    src = project / "src"
    src.mkdir(parents=True)
    version = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    (project / "fai.toml").write_text(
        f'manifest-version = 1\n[package]\nname = "fai-{name}"\nversion = "{version}"\npublish = false\n',
        encoding="utf-8", newline="\n")
    (src / "Build.fai").write_text(
        f'module Build\n\ninternal version : String\nlet version = {json.dumps(version)}\n',
        encoding="utf-8", newline="\n")
    shutil.copyfile(host / f"bin/{name}.fai", src / "Main.fai")
    for path in sources(root, name):
        if (src / path.name).exists():
            raise ValueError(f"duplicate {name} source: {path.name}")
        shutil.copyfile(path, src / path.name)
    if tests:
        shutil.copytree(host / "tests" / name, project / "tests")
        for source in ("bootstrap/releases/0.2.0.json", "bootstrap/producer.json"):
            shutil.copyfile(root / source, project / Path(source).name)
        if name == "installer":
            import release
            for suffix, extension in ((".zip", ".exe"), (".tar.gz", "")):
                release.make_archive(project / ("payload" + suffix), {
                    "bin/fai" + extension: b"executable" * 6554,
                    "LICENSE": b"license", "metadata.json": b"{}",
                })


def build(client, name, destination, *, root=ROOT, tests=False, env=None):
    client = Path(client).resolve(strict=True)
    destination = Path(destination).resolve()
    if SUFFIX and destination.suffix != SUFFIX:
        destination = destination.with_suffix(SUFFIX)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="fai-host-") as directory:
        project = Path(directory).resolve()
        stage(root, name, project, tests=tests)
        command = [client, "--no-daemon", "--no-local", "--offline", "-C", project]
        environment = {**(os.environ if env is None else env), "FAI_CACHE_DIR": str(project / "cache")}
        for key in ("FAI_TOOLCHAIN", "FAI_TOOLCHAIN_DISPATCHED", "FAI_TOOLCHAIN_PROBE"):
            environment.pop(key, None)
        if tests:
            subprocess.run([*command, "test", "tests", "--deny-focused", "--seed", "42"],
                           cwd=project, env=environment, timeout=600, check=True)
        subprocess.run([*command, "build", "--out", destination], cwd=project, env=environment,
                       timeout=900, check=True)
    if not destination.is_file():
        raise ValueError(f"missing built {name}: {destination}")
    return destination


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=["installer"])
    parser.add_argument("--fai", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--test", action="store_true")
    args = parser.parse_args()
    build(args.fai, args.name, args.out, tests=args.test)


if __name__ == "__main__":
    main()
