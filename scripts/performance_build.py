#!/usr/bin/env python3
"""Prepare and exercise the self-hosted compilers for one Linux performance run."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from bootstrap_native import check, run_json
import bootstrap_services as services
import bootstrap_verify as verify
import compiler
import release
import self_hosted


ROOT = compiler.ROOT
TARGET = "x86_64-unknown-linux-gnu"
ARCHIVE = "lib/libfai_runtime.a"


def read(path):
    return json.loads(path.read_bytes())


def prepare_kit(role, output):
    """Keep the production kit intact, including its counter-free SDK."""
    kit = output / "kit"
    if role == "timing":
        env = release.release_environment(TARGET)
        self_hosted.native_graph(ROOT, env)
        seed = self_hosted.producer(ROOT, TARGET, compiler.cache_root())
        tools = self_hosted.native_tools(ROOT, env, "release", TARGET)
        info, proof = self_hosted.build_kit(ROOT, kit, tools, seed, TARGET, env, reproduce=True)
    else:
        client = compiler.ensure(offline=True, profile="ci")
        bundle = read(client.parent.parent / "manifest.json")
        info, proof = bundle["buildInfo"], bundle["selfBuild"]
        shutil.copytree(client.parent.parent, kit)
    return {"compiler": info, "proof": proof}


def checked_kit(role, directory):
    kit = directory / role / "kit"
    receipt = read(directory / role / "build.json")
    info = receipt["compiler"]
    release_mode = role == "timing"
    check(info["sourceId"] == self_hosted.sources(ROOT) and info["target"] == TARGET
          and info["profile"] == ("release" if release_mode else "ci")
          and info["debugAssertions"] is (not release_mode), f"wrong {role} compiler")
    self_hosted.verify_build(info, receipt["proof"], pinned=self_hosted.pinned(ROOT, TARGET),
                             reproduce=release_mode)
    self_hosted.verify_identity(kit, info)
    check(run_json([kit / "bin/fai", "build-info"]) == info, f"{role} compiler changed")
    return kit, info


def compare_sdks(original, measured):
    """Only allocation accounting and the resulting exporter/archive identities can change."""
    check(original["allocationCounters"] is False and measured["allocationCounters"] is True,
          "expected a separate allocation runtime")
    check(original["archive"] == measured["archive"] == "libfai_runtime.a"
          and original["files"][ARCHIVE] != measured["files"][ARCHIVE], "missing measured archive")
    check(original["compiler"]["debugAssertions"] is False and original["compiler"]["profile"] == "release",
          "expected release runtime")

    def common(data):
        issuer = {k: v for k, v in data["compiler"].items() if k not in ("toolBuildId", "backendBuildId")}
        files = {k: v for k, v in data["files"].items() if k != ARCHIVE}
        return {**data, "compiler": issuer, "files": files, "allocationCounters": True}

    check(common(original) == common(measured), "different SDK source, flags, layout or host")


def prepare_allocation(directory, output):
    """Export a separate SDK. Never install it or loosen the production kit checks."""
    kit, info = checked_kit("timing", directory)
    command = ["cargo", "build", "--locked", "--release", "--message-format=json",
               "-p", "fai-driver", "--features", "allocation-stats", "--example", "bootstrap_sdk"]
    records = subprocess.check_output(command, cwd=ROOT, env=release.release_environment(TARGET))
    [exporter] = [row["executable"] for row in map(json.loads, records.splitlines())
                  if row.get("reason") == "compiler-artifact" and row["target"]["name"] == "bootstrap_sdk"
                  and row["profile"]["opt_level"] == "3" and not row["profile"]["debug_assertions"]]
    sdk = output / "sdk"
    metadata = run_json([exporter, sdk])
    metadata["files"] = self_hosted.sdk_contents(sdk)
    compare_sdks(read(kit / "sdk/manifest.json"), metadata)
    self_hosted.write_json(sdk / "manifest.json", metadata)
    return {"compiler": info, "command": command, "sdk": compiler.file_digest(sdk / "manifest.json")}


def checked_allocation(directory):
    kit, info = checked_kit("timing", directory)
    sdk = directory / "allocation/sdk"
    receipt = read(directory / "allocation/build.json")
    metadata = read(sdk / "manifest.json")
    check(receipt["compiler"] == info and compiler.file_digest(sdk / "manifest.json") == receipt["sdk"]
          and self_hosted.sdk_contents(sdk) == metadata["files"], "allocation SDK changed")
    compare_sdks(read(kit / "sdk/manifest.json"), metadata)
    identity = hashlib.sha256(f"{info['toolBuildId']}:{receipt['sdk']}".encode()).hexdigest()
    tools = services.Tools(kit / "libexec/fai-compiler", kit / "libexec/fai-clif-adapter",
                           sdk, identity, "/usr/bin/cc", tuple(metadata["nativeFlags"]))
    return tools, receipt


def prepare(role, directory):
    """Publish a complete role directory once and reverify all its inputs on resume."""
    path = directory / role
    if not path.exists():
        directory.mkdir(exist_ok=True, parents=True)
        with tempfile.TemporaryDirectory(dir=directory) as tmp:
            stage = Path(tmp) / role
            stage.mkdir()
            if role == "allocation":
                receipt = prepare_allocation(directory, stage)
            else:
                receipt = prepare_kit(role, stage)
            self_hosted.write_json(stage / "build.json", receipt)
            stage.rename(path)
    if role == "allocation":
        checked_allocation(directory)
    else:
        checked_kit(role, directory)


def observe(program, size, answer):
    env = {**os.environ, "FAI_REPORT_ALLOCATIONS": "1"}
    env.pop("FAI_REPORT_RSS", None)
    result = subprocess.run([program, str(size), "1", "run"], env=env, capture_output=True,
                            check=True, timeout=180)
    check(result.stdout == f"{answer}\n".encode(), f"{program}: incorrect answer at {size}")
    [line] = result.stderr.splitlines()
    prefix = b"fai-allocation-stats: "
    check(line.startswith(prefix), "missing allocation window")
    stats = json.loads(line[len(prefix):])
    check(stats["domain"] == "fai-object-storage-v1"
          and stats["finalLiveBytes"] == stats["baselineLiveBytes"]
          and stats["finalLiveObjects"] == stats["baselineLiveObjects"],
          f"{program}: unbalanced allocation window")
    return stats


def allocations(directory, reporter, output):
    """Compile identical source with one setting changed, using isolated object caches."""
    tools, receipt = checked_allocation(directory)
    self_hosted.write_json(output / "compiler-info.json", {**receipt, "allocationStats": True})
    for case in run_json([reporter, "allocation-programs"]):
        folder = output / case["name"]
        folder.mkdir()
        source = folder / "workload.fai"
        source.write_bytes(case["source"].encode())
        for label, mode in [("enabled", "default"), (case["control"], case["control"])]:
            with tempfile.TemporaryDirectory() as tmp:
                row = services.build(tools, Path(tmp) / "work", [source], mode)
                executable = folder / label
                shutil.copy2(row["program"], executable)
                identity = run_json([reporter, "fingerprint", executable])["blake3"]
                module = case["source"].splitlines()[0].removeprefix("module ")
                batches = {o["name"]: read(Path(o["object"]).with_name("batch.json"))
                           for o in row["objects"] if o["name"].startswith(module + ".")}
                check(module + ".main" in batches, f"missing native entry for {module}")
                self_hosted.write_json(folder / f"{label}.ir", {
                    "mode": mode, "executableHash": identity, "compilerId": tools.identity,
                    "sourceHash": case["sourceHash"], "functions": services.shapes(row), "batches": batches,
                })
            for size, answer in zip(case["inputs"], case["answers"], strict=True):
                stats = observe(executable, size, answer)
                record = {"methodology": "allocation-ablation-v1", "algorithm": case["name"],
                          "control": label, "sourceHash": case["sourceHash"],
                          "compilerId": tools.identity, "executableHash": identity,
                          "size": size, "iterations": 1, "counters": stats}
                print("ALLOCSTAT\t" + json.dumps(record, separators=(",", ":")), flush=True)
        check(source.read_bytes() == case["source"].encode(), "allocation source changed")
    checked_allocation(directory)


def guards(directory, output):
    """Retain the full, declaration-checked named test report and measured executable."""
    kit, _ = checked_kit("guards", directory)
    project = ROOT / "compiler/perceus"
    client = kit / "bin/fai"
    program = output / "measure"
    result = run_json([client, "--no-local", "--no-daemon", "--frozen", "--message-format=json",
                       "-C", project, "build", "--bin", "measure", "--out", program], timeout=300)
    check(result["ok"] and Path(result["artifact"]).samefile(program), "failed to build ownership probes")
    report = output / "tests.json"
    verify.run_private_suites(client, project, program=program, report_path=report)
    shutil.copytree(project / "tests", output / "tests", ignore=shutil.ignore_patterns(".fai"))
    sys.stdout.buffer.write(report.read_bytes())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("prepare").add_argument("role", choices=("timing", "allocation", "guards"))
    sub.add_parser("allocations").add_argument("reporter", type=Path)
    sub.add_parser("guards")
    args = parser.parse_args()
    check(compiler.host()[0] == TARGET, "the complete checkpoint requires Linux x86-64")
    directory = args.directory.resolve()
    if args.action == "prepare":
        prepare(args.role, directory)
    else:
        output = Path(os.environ["FAI_BENCH_ARTIFACT_DIR"]).resolve()
        if args.action == "allocations":
            allocations(directory, args.reporter.resolve(), output)
        else:
            guards(directory, output)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, compiler.BundleError, subprocess.SubprocessError) as error:
        sys.exit(f"benchmark build: {error}")
