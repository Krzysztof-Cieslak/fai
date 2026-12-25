"""Freeze Cargo's runtime archive, static link flags and search paths for the Fai SDK exporter."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

import compiler


def archive_name(target):
    return "fai_runtime.lib" if target.endswith("-msvc") else "libfai_runtime.a"


def command(target, directory, counters=False):
    features = ["--features", "allocation-stats"] if counters else []
    return ["cargo", "rustc", "--locked", "--release", "--target", target, "--target-dir", str(directory),
            "-p", "fai-runtime", "--lib", "--crate-type", "staticlib", "--message-format=json",
            *features, "--", "--print", "native-static-libs"]


def link_inputs(stdout, stderr):
    """Use the current invocation's build-script records, excluding unrelated old Cargo outputs."""
    notes = [stderr.decode("utf-8", "replace")]
    directories = []
    for line in stdout.splitlines():
        record = json.loads(line)
        if record.get("reason") == "compiler-message":
            notes.append(record["message"]["message"])
        if record.get("reason") == "build-script-executed":
            for value in record["linked_paths"]:
                kind, separator, path = value.partition("=")
                if not separator:
                    path = value
                elif kind not in ("native", "all"):
                    continue
                if path and Path(path) not in directories:
                    directories.append(Path(path))
    flags = {line.split("native-static-libs:", 1)[1].strip() for note in notes
             for line in note.splitlines() if "native-static-libs:" in line}
    if len(flags) != 1 or not next(iter(flags)):
        raise compiler.BundleError("expected the runtime archive's native-static-libs note")
    return next(iter(flags)).split(), directories


def pack(output, runtime, directories, metadata):
    """Preserve search order. The SDK exporter selects the libraries the runtime actually names."""
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        staged = Path(temporary) / output.name
        roots = []
        with zipfile.ZipFile(staged, "w") as archive:
            archive.write(runtime, "lib/" + runtime.name)
            for folder in directories:
                if not folder.is_dir():
                    continue
                relative = f"native/{len(roots)}"
                libraries = sorted(file for file in folder.iterdir()
                                   if re.fullmatch(r"[a-zA-Z0-9_-][a-zA-Z0-9_.-]*\.(a|lib)", file.name)
                                   and file.is_file())
                if libraries:
                    roots.append(relative)
                    for file in libraries:
                        archive.write(file, relative + "/" + file.name)
            archive.writestr("link.json", json.dumps({**metadata, "directories": roots}, sort_keys=True))
        os.replace(staged, output)


def build(root, env, profile, target, directory, output, *, counters=False):
    """The archive is always optimized. Assertion and counter settings follow the selected kit."""
    args = command(target, directory, counters)
    settings = {**env, "CARGO_TERM_COLOR": "never",
                "CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS": "false" if profile == "release" else "true"}
    run = subprocess.run(args, cwd=root, env=settings, capture_output=True)
    if run.returncode:
        for line in run.stdout.splitlines():
            message = json.loads(line).get("message")
            if message:
                print(message.get("rendered") or message["message"], file=sys.stderr)
        print(run.stderr.decode("utf-8", "replace"), file=sys.stderr)
        run.check_returncode()
    flags, directories = link_inputs(run.stdout, run.stderr)
    archive = directory / target / "release" / archive_name(target)
    version = subprocess.check_output([env.get("RUSTC") or "rustc", "-vV"], cwd=root, env=env).decode()
    metadata = {"target": target, "profile": profile, "nativeFlags": flags, "rustc": version,
                "settings": {**compiler.build_environment(settings), "TARGET": target, "FAI_BUILD_PROFILE": profile,
                             "CARGO_FEATURE_ALLOCATION_STATS": str(counters).lower()}}
    pack(output, archive, directories, metadata)
    return args


def extract(bundle, directory, target, profile):
    """Only plain runtime inputs can enter the private link directory."""
    directory.mkdir()
    with zipfile.ZipFile(bundle) as archive:
        seen = set()
        for item in archive.infolist():
            name = item.filename
            if (name in seen or item.is_dir() or item.file_size > 1 << 30 or
                    (name not in ("link.json", "lib/" + archive_name(target))
                     and not re.fullmatch(r"native/[0-9]+/[A-Za-z0-9_-][A-Za-z0-9_.-]*\.(?:a|lib)", name))):
                raise compiler.BundleError(f"unexpected runtime bundle entry: {name}")
            seen.add(name)
            path = directory / name
            path.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(item) as source, path.open("xb") as sink:
                shutil.copyfileobj(source, sink)
    metadata = json.loads((directory / "link.json").read_bytes())
    if (metadata["target"] != target or metadata["profile"] != profile
            or "lib/" + archive_name(target) not in seen
            or metadata["directories"] != [f"native/{i}" for i in range(len(metadata["directories"]))]
            or any(not (directory / folder).is_dir() for folder in metadata["directories"])
            or not metadata["nativeFlags"] or not all(isinstance(flag, str) and flag for flag in metadata["nativeFlags"])):
        raise compiler.BundleError("invalid runtime bundle or platform")
    return metadata
