#!/usr/bin/env python3
"""Build and run the Fai benchmark programs with an explicitly selected installation."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
SUFFIX = ".exe" if os.name == "nt" else ""


def embed(root, src):
    """Keep reports reproducible from the retained binary after its checkout is removed."""
    def literal(text):
        return json.dumps(text, ensure_ascii=False)

    def contents(path):
        return literal(path.read_bytes().decode("utf-8"))

    home = root / "benchmarks"
    sources = {file.relative_to(home / "fixtures").as_posix(): file
               for file in (home / "fixtures").rglob("*") if file.is_file()}
    sources.update({"algorithms/" + file.name: file for file in (root / "samples/algorithms").glob("*.fai")})
    sources["workloads.json"] = home / "workloads.json"
    sources["peers/rust.json"] = home / "peers/rust.json"
    for name in ("Cargo.toml", "Cargo.lock"):
        sources["peers/" + name] = home / "peers" / (name + ".in")
    with (src / "BenchAssets.fai").open("w", encoding="utf-8", newline="\n") as module:
        module.write("module BenchAssets\n\ninternal read : String -> Result String String\n"
                     "let read name =\n  match name with\n")
        for name, path in sorted(sources.items()):
            module.write(f"  | {literal(name)} -> Ok {contents(path)}\n")
        module.write('  | _ -> Err ("missing benchmark input " ++ name)\n')


def stage(project, root=ROOT, *, tests=False):
    src = project / "src"
    src.mkdir(parents=True)
    (project / "fai.toml").write_text(
        'manifest-version = 1\n[package]\nname = "benchmarks"\nversion = "0.1.0"\npublish = false\n',
        encoding="utf-8", newline="\n")
    shutil.copyfile(root / "benchmarks/bin/Bench.fai", src / "Main.fai")
    embed(root, src)
    paths = [*sorted((root / "benchmarks/src").rglob("*.fai")),
             *sorted((root / "compiler/src/vendor/json").glob("*.fai")),
             *sorted((root / "compiler/host/vendor/compression").glob("*.fai")),
             root / "compiler/src/tooling/ToolData.fai", root / "compiler/src/tooling/ToolWire.fai",
             root / "compiler/host/src/Host.fai", root / "compiler/host/src/HostProcess.fai",
             root / "compiler/host/client/HostFiles.fai"]
    for path in paths:
        if (src / path.name).exists():
            raise ValueError(f"duplicate benchmark source: {path.name}")
        shutil.copyfile(path, src / path.name)
    if tests:
        shutil.copytree(root / "benchmarks/tests", project / "tests")


def build(client, output=None, *, tests=False, root=ROOT, env=None):
    client = Path(client).resolve(strict=True)
    env = {**(os.environ if env is None else env), "FAI_BENCH_COMPILER": str(client)}
    for name in ("FAI_TOOLCHAIN", "FAI_TOOLCHAIN_PROBE", "FAI_TOOLCHAIN_DISPATCHED",
                 "FAI_REPORT_ALLOCATIONS", "FAI_REPORT_RSS"):
        env.pop(name, None)
    with tempfile.TemporaryDirectory(prefix="fai-bench-") as temporary:
        project = Path(temporary).resolve()
        stage(project, root, tests=tests)
        cmd = [client, "--no-local", "--no-daemon", "--offline", "-C", project]
        if tests:
            subprocess.run([*cmd, "test", "tests", "--deny-focused", "--seed", "42"],
                           cwd=project, env=env, timeout=600, check=True)
        if output is not None:
            output = Path(output).resolve()
            if SUFFIX and output.suffix != SUFFIX:
                output = output.with_suffix(SUFFIX)
            output.parent.mkdir(parents=True, exist_ok=True)
            subprocess.run([*cmd, "build", "--out", output], cwd=project, env=env, timeout=900, check=True)
            if not output.is_file():
                raise ValueError(f"missing benchmark executable: {output}")
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, default=os.getenv("FAI_BENCH_COMPILER") or os.getenv("FAI_BOOTSTRAP_TEST_CLIENT"))
    parser.add_argument("--out", type=Path)
    parser.add_argument("--test", action="store_true", help="run the named benchmark tests")
    parser.add_argument("args", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.fai:
        parser.error("set FAI_BENCH_COMPILER or pass --fai with an installed bin/fai")
    if not (args.test or args.args or args.out):
        parser.error("choose a benchmark suite, --test or --out")
    with tempfile.TemporaryDirectory(prefix="fai-run-bench-") as directory:
        destination = args.out or (Path(directory) / "fai-bench" if args.args else None)
        program = build(args.fai, destination, tests=args.test)
        if args.args:
            env = {**os.environ, "FAI_BENCH_COMPILER": str(args.fai.resolve())}
            return subprocess.run([program, *args.args], cwd=ROOT, env=env).returncode
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
