#!/usr/bin/env python3
"""Rebuild the compiler using a verified release and exercise its native installation."""

import argparse
import json
import os
from pathlib import Path
import tempfile

import bootstrap_costs as costs
import bootstrap_feedback as feedback
from bootstrap_native import check
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import bootstrap_verify as verify
import compiler
import compiler_tests
import release
import self_hosted


ROOT = compiler.ROOT
OUT = portable.OUT


def prepare(target):
    portable.configure(target)
    revision = portable.source_revision(ROOT)
    OUT.mkdir(parents=True, exist_ok=True)
    seed = self_hosted.producer(ROOT, target, compiler.cache_root())
    graph = self_hosted.native_graph(ROOT, os.environ)
    tools = self_hosted.native_tools(ROOT, os.environ, "ci", target)
    return revision, seed, graph, tools


def native(target):
    revision, seed, graph, tools = prepare(target)
    folder = rebuild.new_run(OUT, "native")
    kit = folder / "bundle"
    info, proof = self_hosted.build_kit(ROOT, kit, tools, seed, target, os.environ,
                                       reproduce=True, evidence=folder)
    report = {"schemaVersion": 1, "target": target, "commit": revision, "nativePackages": graph,
              "buildInfo": info, "selfBuild": proof}
    release.verify_self_build(report)
    package = folder / "candidate.zip"
    portable.pack(kit, rebuild.inventory(kit), package)
    report["archive"] = compiler.file_digest(package)
    relocated = folder / "relocated compiler"
    kit.rename(relocated)
    client = relocated / "bin" / compiler.executable_name(info)
    check(portable.recovery(client, seed) == info, "damaged installation did not recover")
    compiler_tests.run(client, False)
    for name, (expected, _) in verify.CASES.items():
        source = ROOT / "bootstrap/fixtures/qualification" / (name + ".fai")
        verify.check_run(client, source, expected)
        program = folder / (name + client.suffix)
        portable.command([client, "--offline", "--no-daemon", "build", source, "--out", program])
        check(portable.command([program]).stdout == expected.encode(), f"incorrect {name} result")
    report["fixtures"] = sorted(verify.CASES)
    check(portable.source_revision(ROOT) == revision and self_hosted.sources(ROOT) == info["sourceId"],
          "compiler sources changed during native qualification")
    self_hosted.verify_identity(relocated, info)
    rebuild.write(folder / "native.json", report)
    self_hosted.write_json(OUT / "reports" / f"native-{target}.json", report)


def reports(directory):
    """Verify the exact matrix and compare the target-independent compiler observations."""
    revision = rebuild.history(ROOT)
    check(revision == os.environ.get("BOOTSTRAP_REVISION", revision), "checkout differs from requested source")
    expected = {f"native-{host}.json": host for host in portable.targets()}
    observed = {path.name for path in directory.glob("*.json")}
    check(expected.keys() == observed, "missing or unexpected native report")
    source_id = self_hosted.sources(ROOT)
    shared = None
    print(f"### Fai self-builds on `{revision}`\n")
    print("| Host | Objects | Reproduced compiler SHA-256 |")
    print("|---|---:|---|")
    for name, host in expected.items():
        row = json.loads((directory / name).read_bytes())
        info = row["buildInfo"]
        check(row["schemaVersion"] == 1 and row["commit"] == revision and row["target"] == info["target"] == host
              and info["profile"] == "ci" and info["debugAssertions"] and info["sourceId"] == source_id
              and row["fixtures"] == sorted(verify.CASES)
              and row["nativePackages"] == sorted(self_hosted.NATIVE_PACKAGES),
              f"{host}: incorrect source, host or test coverage")
        release.verify_self_build(row)
        proof = row["selfBuild"]
        if shared is None:
            shared = proof["semantics"]
        check(proof["semantics"] == shared, f"{host}: cross-platform compiler semantics differ")
        print(f"| `{host}` | {proof['objects']:,} | `{proof['second']}` |")
    print(f"\nAll hosts agree on {shared['definitions']:,} definitions and {shared['blocks']:,} ownership blocks.")


def isolated():
    target = "x86_64-unknown-linux-gnu"
    revision, seed, graph, tools = prepare(target)
    # Another Cargo build can replace the paths in target/ci while the
    # isolated generations run. Reopen the same verified adapter throughout.
    with tempfile.TemporaryDirectory(dir=OUT) as tmp:
        frozen = portable.freeze_tools(Path(tmp) / "host", tools)
        isolated_build(target, revision, seed, graph, frozen)


def isolated_build(target, revision, seed, graph, tools):
    binaries = OUT / "sdk"
    binaries.mkdir(exist_ok=True)
    entry = self_hosted.pinned(ROOT, target)
    self_hosted.verify_producer(seed, entry)
    with tempfile.TemporaryDirectory(dir=binaries) as directory:
        first = portable.compiler_one(seed, ROOT / "compiler", Path(directory))
        sdk, metadata = self_hosted.export_sdk(ROOT, binaries, tools, target, "ci", first)
    manifest = {"schemaVersion": 1, "sha256": entry["compiler"]["executableSha256"],
                "buildInfo": entry["buildInfo"], "release": self_hosted.PRODUCER}
    self_hosted.write_json(OUT / "seed/ci/manifest.json", manifest)
    adapter = tools["fai-clif-adapter"]
    linker = {"path": "/usr/bin/cc"}
    report = rebuild.create(ROOT, OUT, seed, manifest, adapter, sdk, metadata, linker)
    inputs, programs, baseline = rebuild.restore(ROOT, OUT, manifest, adapter, sdk, metadata, linker, report)
    run = OUT / "rebuilds" / report["directory"]
    answers = verify.mutations(seed, inputs, programs, baseline, run / "mutations")
    self_hosted.verify_producer(seed, entry)
    rebuild.write(run / "mutations.json", answers)
    check(revision == portable.source_revision(ROOT) == report["sourceRevision"], "checkout changed during rebuild")
    self_hosted.write_json(OUT / "reports/self-build-ci.json", {**report, "nativePackages": graph})
    print(f"Verified {report['objects']:,} identical objects and typed/owned IR `{report['core']}`.")


def benchmark(client, folder):
    """Measure implementation edits in a disposable checkout, retaining answers and work counts."""
    revision = portable.source_revision(ROOT)
    folder.mkdir(parents=True)
    kit = client.resolve(strict=True).parent.parent
    result = {"schemaVersion": 1, "commit": revision, "machine": feedback.machine_info(), "results": {}}
    with feedback.scratch(folder, revision) as source:
        tools, result["compiler"] = feedback.kit_tools(kit, source)
        project = source / "compiler"
        for name in ("diagnostics", "test-command", "test-backend", "build-command", "build-backend"):
            with tempfile.TemporaryDirectory(dir=folder) as temporary:
                if name == "diagnostics":
                    row = feedback.fai_check(tools, project, Path(temporary))
                else:
                    operation, task = name.split("-")
                    row = feedback.fai_session(tools, project, Path(temporary), operation, task)
                summary = feedback.metrics(row["samples"], diagnostics=name == "diagnostics")
                result["results"][name] = summary
                rebuild.write(folder / (name + ".json"), row)
                print(f"{name}: median edit {summary['edit']['medianNs'] / 1e6:.2f} ms", flush=True)
    check(revision == portable.source_revision(ROOT), "source changed during measurement")
    rebuild.write(folder / "summary.json", result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("native").add_argument("--target", choices=portable.release_targets(), required=True)
    commands.add_parser("reports").add_argument("directory", type=Path)
    commands.add_parser("isolated")
    bench = commands.add_parser("benchmark")
    bench.add_argument("--fai", type=Path, required=True)
    bench.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "native":
        native(args.target)
    elif args.command == "reports":
        reports(args.directory)
    elif args.command == "isolated":
        isolated()
    else:
        benchmark(args.fai, args.output.resolve())
        costs.run(args.fai.resolve().parent.parent, costs.CONTROLS)


if __name__ == "__main__":
    main()
