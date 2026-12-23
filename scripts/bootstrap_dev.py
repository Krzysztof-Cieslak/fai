#!/usr/bin/env python3
"""Build the edited Fai compiler with a trusted private kit and run one command through it."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from bootstrap_native import check
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import bootstrap_verify as verify
import compiler


def identify(root):
    """The private client verifies its compiler, adapter and complete SDK at startup."""
    manifest = rebuild.regular(root / "candidate.json")
    selected = json.loads(manifest.read_bytes())
    client = rebuild.regular(root / "bin" / ("fai" + portable.SUFFIX))
    check(compiler.file_digest(client) == selected["client"], "private client checksum mismatch")
    info = json.loads(subprocess.check_output([client, "build-info"], timeout=60))
    check(info["toolBuildId"] == info["backendBuildId"] == compiler.file_digest(manifest)
          and info["target"] == selected["target"] and info["sourceId"] == selected["sources"],
          "client did not activate the selected private installation")
    return client, selected


def inputs(project):
    sources = rebuild.inventory(project / "src")
    check("Main.fai" in sources, "missing compiler entry point")
    manifests = [compiler.file_digest(rebuild.regular(project / name)) for name in ("fai.toml", "fai.lock")]
    return sources, manifests


def build(kit, project, work, *, daemon=True):
    """The producer may predate the working tree. Never overwrite any part of it."""
    identity = compiler.file_digest(rebuild.regular(kit / "candidate.json"))
    producer, original = identify(kit)
    before = inputs(project)
    sdk = kit / "sdk"
    metadata = json.loads(rebuild.regular(sdk / "manifest.json").read_bytes())
    adapter = kit / "libexec" / ("fai-clif-adapter" + portable.SUFFIX)
    tools = {"bootstrap_client": producer, "fai-clif-adapter": rebuild.regular(adapter)}
    executable = work / ("fai-boot" + portable.SUFFIX)
    args = [producer, "--no-local", "--frozen"]
    if not daemon:
        args.append("--no-daemon")
    subprocess.run([*args, "-C", project, "build", "--bin", "fai-boot", "--out", executable],
                   check=True, timeout=900, stdout=sys.stderr)
    check(inputs(project) == before, "compiler inputs changed during the build; retry")
    root = work / "kit"
    client, current = portable.stage(rebuild.regular(executable), root, sdk, metadata, tools, before[0])
    check(all(current[key] == original[key] for key in ("target", "client", "adapter", "sdk", "hostToolBuildId"))
          and compiler.file_digest(kit / "candidate.json") == identity,
          "the producer's native inputs changed during the build")
    check(identify(root) == (client, current), "the new installation differs from the edited compiler")
    return client


def run(kit, command, *, perceus=False, daemon=True, root=compiler.ROOT):
    project = root / "compiler"
    target = root / "target"
    target.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="fai-dev-", dir=target) as tmp:
        client = build(kit, project, Path(tmp), daemon=daemon)
        if perceus:
            verify.run_perceus(client, project / "perceus", Path(tmp))
            return 0
        # Only the stable producer keeps a daemon. The edited compiler and
        # its private installation expire as soon as this command returns.
        return subprocess.run([client, "--no-daemon", *command]).returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kit", required=True, type=Path, help="trusted, extracted private Fai installation")
    parser.add_argument("--no-daemon", action="store_true", help="also build the compiler in a fresh process")
    parser.add_argument("--perceus", action="store_true", help="build and test the native ownership package")
    parser.add_argument("command", nargs=argparse.REMAINDER, help="-- followed by a Fai command and its arguments")
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if args.perceus == bool(command):
        parser.error("choose --perceus or supply a Fai command after --")
    try:
        return run(args.kit.resolve(strict=True), command, perceus=args.perceus, daemon=not args.no_daemon)
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"compiler development: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
