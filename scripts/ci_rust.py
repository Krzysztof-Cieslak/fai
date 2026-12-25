#!/usr/bin/env python3
"""Identify reusable native tests and report Rust dependency cache contents."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

import ci
import compiler


def test_key(root, native, tools):
    """Include compile-time fixtures and absolute paths embedded by Cargo's integration tests."""
    digest = hashlib.sha256(json.dumps([str(root.resolve()), native, tools], sort_keys=True).encode())
    tracked = subprocess.check_output([
        "git", "ls-files", "-z", "--", "crates", "samples", "bootstrap", ".config/nextest.toml",
        "scripts/ci_rust.py", "scripts/ci_tests.py", "scripts/cross_os.py", "scripts/check-nextest-partition.sh",
    ], cwd=root)
    for name in sorted(filter(None, tracked.split(b"\0"))):
        path = root / name.decode()
        if not path.is_file() or path.is_symlink():
            raise ValueError(f"unexpected native test input: {path}")
        digest.update(b"\0" + name + b"\0" + compiler.file_digest(path).encode())
    return digest.hexdigest()


def archive_key(root):
    native = compiler.native_key(compiler.identity(root, profile="ci"), root)
    tools = [subprocess.check_output(command, cwd=root, text=True).strip()
             for command in (["rustc", "-vV"], ["cargo", "--version"], ["cargo", "nextest", "--version"])]
    tools.append(str((root / os.environ.get("CARGO_TARGET_DIR", "target")).resolve()))
    return test_key(root, native, tools)


def peer_sources(root):
    """Materialize only the comparison blobs missing from a sparse CI clone."""
    pin = json.loads((root / "benchmarks/peers/rust.json").read_bytes())
    revision = pin["revision"]
    if not re.fullmatch(r"[0-9a-f]{40}", revision) or not pin["files"]:
        raise ValueError("invalid comparison source revision or inventory")
    # Checkout can omit blobs even with full commit history. Reading the archive
    # resolves them through the checkout's promisor remote before offline tests.
    subprocess.run(["git", "--no-replace-objects", "archive", revision, "--", *pin["files"]],
                   cwd=root, stdout=subprocess.DEVNULL, check=True)


def inventory(target):
    """Count compiled Rust libraries, not empty directories or metadata markers."""
    count = size = 0
    for artifact in target.rglob("*"):
        if artifact.parent.name != "deps" or artifact.suffix not in {".rlib", ".rmeta"}:
            continue
        if artifact.is_symlink():
            continue
        try:
            metadata = artifact.stat()
        except FileNotFoundError:
            continue
        if artifact.is_file() and metadata.st_size:
            count += 1
            size += metadata.st_size
    return {"artifacts": count, "bytes": size}


def report(target, stage, hit):
    observed = inventory(target)
    hit = hit == "true" if stage == "restored" else None
    print(json.dumps({"stage": stage, "cacheHit": hit, **observed}, sort_keys=True))
    cache_status = f"Exact cache hit: **{'yes' if hit else 'no'}**\n\n" if hit is not None else ""
    ci.summary(f"### Rust artifacts: {stage}\n\n"
               f"{cache_status}"
               f"Compiled libraries: **{observed['artifacts']:,}** "
               f"(**{observed['bytes'] / 1024 / 1024:.1f} MiB**). "
               "Counts include rlib/rmeta artifacts, not empty cache markers.")
    if stage == "restored" and hit and not observed["artifacts"]:
        print("::warning::Rust cache key matched but contained no compiled libraries; Cargo will rebuild them.")
    return observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("test-key")
    sub.add_parser("peer-sources")
    cache = sub.add_parser("cache")
    cache.add_argument("--target", type=Path, default=Path("target"))
    cache.add_argument("--stage", choices=("restored", "built"), required=True)
    cache.add_argument("--hit", choices=("true", "false", ""), default="false")
    args = parser.parse_args()
    if args.action == "peer-sources":
        peer_sources(ci.ROOT)
        return
    elif args.action == "test-key":
        key = archive_key(ci.ROOT)
        print(f"Native test archives: {key}")
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print(f"key={key}", file=output)
        return
    report(args.target, args.stage, args.hit)


if __name__ == "__main__":
    main()
