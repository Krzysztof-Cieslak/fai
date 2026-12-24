#!/usr/bin/env python3
"""Install the package workspace's pinned release into a new directory."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import zipfile

PIN = Path(__file__).with_name("compiler.json")
RELEASES = "https://github.com/Krzysztof-Cieslak/fai/releases/download"


def host():
    cpu = {"amd64": "x86_64", "x86_64": "x86_64", "arm64": "aarch64", "aarch64": "aarch64"}
    os_name = {"linux": "unknown-linux-gnu", "darwin": "apple-darwin", "win32": "pc-windows-msvc"}
    return f"{cpu[platform.machine().lower()]}-{os_name[sys.platform]}"


def download(cache, version, name, digest, size=None):
    """Cache only compressed release assets. Check restored bytes before extraction."""
    path = cache / name
    if path.is_symlink():
        raise ValueError(f"unexpected link in the release cache: {name}")
    if not path.exists():
        cache.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=cache) as directory:
            staged = Path(directory) / name
            with urllib.request.urlopen(f"{RELEASES}/v{version}/{name}", timeout=180) as response:
                staged.write_bytes(response.read((size or 1024 * 1024) + 1))
            verify(staged, digest, size)
            staged.replace(path)
    else:
        verify(path, digest, size)
    return path


def verify(path, digest, size):
    with path.open("rb") as source:
        if ((size is not None and path.stat().st_size != size)
                or hashlib.file_digest(source, "sha256").hexdigest() != digest):
            raise ValueError(f"unexpected size or SHA-256 for {path.name}")


def install(destination, cache, pin, target):
    version = pin["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*)?", version, re.ASCII):
        raise ValueError("expected an exact published Fai version")
    manifest = download(cache, version, "release.json", pin["releaseSha256"])
    release = json.loads(manifest.read_bytes())
    if (release["kind"] != "fai-compiler" or release["schemaVersion"] != 1
            or release["version"] != version or release["tag"] != f"v{version}"):
        raise ValueError("release does not match the package compiler pin")
    entry = release["targets"][target]
    info, asset = entry["buildInfo"], entry["compiler"]
    windows = target.endswith("-windows-msvc")
    name = f"fai-{version}-{target}." + ("zip" if windows else "tar.gz")
    if (asset["name"] != name or info["version"] != version or info["target"] != target
            or info["profile"] != "release" or info["debugAssertions"] is not False):
        raise ValueError("expected a release compiler for this host")
    archive = download(cache, version, name, asset["sha256"], asset["size"])
    destination.mkdir(parents=True)
    if windows:
        with zipfile.ZipFile(archive) as source:
            source.extractall(destination)
    else:
        with tarfile.open(archive, "r:gz") as source:
            source.extractall(destination, filter="data")
    binary = destination / "bin" / ("fai.exe" if windows else "fai")
    verify(binary, asset["executableSha256"], None)
    if json.loads(subprocess.check_output([binary, "build-info"], timeout=60)) != info:
        raise ValueError("installed compiler does not match the pinned release")
    print(f"Fai {version} · {target} · {info['toolBuildId']}", file=sys.stderr)
    return binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--cache", type=Path, help="directory for this release's downloads")
    parser.add_argument("--github-path", action="store_true", help="activate for later workflow steps")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        binary = install(args.destination.absolute(), args.cache or Path(directory),
                         json.loads(PIN.read_bytes()), host())
    if args.github_path:
        with open(os.environ["GITHUB_PATH"], "a", encoding="utf-8") as output:
            print(binary.parent, file=output)
    print(binary)


if __name__ == "__main__":
    main()
