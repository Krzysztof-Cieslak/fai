#!/usr/bin/env python3
"""Check that disabling an optimization trips its named Fai allocation assertion."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib

import bootstrap_feedback as feedback
from bootstrap_native import check
import bootstrap_rebuild as rebuild
import bootstrap_services as services
import bootstrap_verify as verify
from bootstrap_workspace import identity
import compiler


# Each fragment must select exactly one source declaration. All expected
# answers and numerical budgets belong to the Fai tests.
CONTROLS = {
    "no-affine-recursion": ("FixedSpaceTests", "repeated scaled scores retain only the shared input"),
    "no-aggregate-helpers": ("FixedSpaceTests", "an immediately deconstructed optional pair"),
    "no-callbacks": ("PerceusTests", "a Float array map and fold"),
    "no-collections": ("PerceusTests", "a unique map moves each record"),
    "no-constructors": ("PerceusTests", "the next integer shares"),
    "no-dictionaries": ("PerceusTests", "a selected method uses the captured amount"),
    "no-direct-prefix": ("FixedSpaceTests", "an immediate pipe returns its counter and state"),
    "no-fusion": ("PerceusTests", "a fused array sum"),
    "no-hash-list-fold": ("CollectionReadTests", "fold a dictionary enumeration without pairs or links"),
    "no-inline": ("RebuildTests", "sorted Dict insertion and rotations"),
    "no-int-state": ("PerceusTests", "a direct cursor and list return"),
    "no-loop-fields": ("FixedSpaceTests", "alternating constructors need only the incoming cell"),
    "no-loops": ("MapOwnerTests", "a callback parameter maps a unique array"),
    "no-map-reuse": ("PerceusTests", "a unique array map transfers"),
    "no-native": ("FixedSpaceTests", "a decimal prefix read"),
    "no-options": ("PerceusTests", "a direct present option"),
    "no-ordered-list-fold": ("FixedSpaceTests", "a materialized list fold keeps its Float accumulator"),
    "no-parameterized-results": ("PerceusTests", "checking a retained reading"),
    "no-partial-list-fold": ("FixedSpaceTests", "a partial fold keeps its scale"),
    "no-results": ("PerceusTests", "an immediately matched pair"),
    "no-reuse": ("PerceusTests", "mapping fifty unique cells"),
    "no-set-difference-list": ("OrderedUpdateTests", "enumerating equal sets needs no intermediate cells"),
    "no-spread": ("PerceusTests", "a loop carries and returns both Float components"),
    "no-stack": ("PerceusTests", "a confined capturing callback"),
    "no-static": ("PerceusTests", "a closed constructor returns its permanent cell"),
    "no-suspensions": ("PullSourceTests", "an independent resumable calculation"),
    "no-tokens": ("PerceusTests", "an imported constructor recycles"),
}


def declarations(project, modes):
    selected = {}
    for mode in modes:
        module, fragment = CONTROLS[mode]
        path = f"tests/{module}.fai"
        sites = verify.suite_sites(project / path)
        matches = [(line, column, json.loads(title)) for (line, column), (kind, title) in sites.items()
                   if kind == "test" and fragment in json.loads(title)]
        check(len(matches) == 1, f"{mode}: expected one allocation test, found {matches}")
        line, column, title = matches[0]
        selected[mode] = path, {"line": line, "column": column}, title
    return selected


def sources(project):
    """The measure binary uses only its own library and the embedded standard modules."""
    manifest = tomllib.loads((project / "fai.toml").read_text(encoding="utf-8"))
    [entry] = [item for item in manifest["bin"] if item["name"] == "measure"]
    check(not manifest.get("dependencies"), "unexpected native workload dependency")
    owner = identity(manifest["package"]["name"])
    inputs = [(entry["path"], "E" + identity(entry["name"]))]
    inputs.extend((p.relative_to(project).as_posix(), "L") for p in sorted((project / "src").rglob("*.fai")))
    return [(identity("\0".join((owner, role, name))), owner, role, name,
             rebuild.regular(project / name).read_bytes()) for name, role in inputs]


def build(tools, mode, folder, files):
    """Use one fresh workspace with a complete standard library for each build."""
    work = folder / "work"
    with services.session(lambda _action, _default, path: tools("workspace", mode, path), work) as process:
        ready, _ = services.exchange(process, "cancel", [])
        check(ready["ok"] and not ready["cancelled"], f"{mode}: workspace did not start")
        frame = ["fai-workspace-1", "build", files[0][0]]
        for key, owner, role, name, data in files:
            (work / f"{key}.fai").write_bytes(data)
            frame.extend(["source", key, "read", owner, role, "selected", "name", key, name,
                          f"package:{owner}:"])
        (work / "request").write_bytes("\0".join([*frame, "end"]).encode())
        row, _ = services.exchange(process, "request", [], timeout=300)
        check(row.get("ok") and not row["diagnostics"] and row["objects"]
              and not any(item["hit"] for item in row["objects"]),
              f"{mode}: isolated build failed: {row.get('diagnostics', [])[:3]}")
        return rebuild.regular(Path(row["program"])).resolve()


def detected(mode, site, result):
    """A crash, leak, wrong answer or unrelated assertion cannot validate a control."""
    path, location, title = site
    check(result.returncode == 1 and not result.stderr,
          f"{mode}: expected an assertion failure, exit {result.returncode}: {result.stderr[:300]!r}")
    row = json.loads(result.stdout)
    check(row["schemaVersion"] == 2 and not row["ok"] and not row["focused"] and row["total"] == 1
          and row["summary"]["failed"] == 1 and row["diagnostics"]
          and all(d["code"] == "FAI6009" for d in row["diagnostics"]),
          f"{mode}: expected a single failed test: {row['diagnostics'][:2]}")
    [event] = row["events"]
    check(event["source"] == {"file": path, "origin": "user"} and event["location"] == location
          and event["path"][-1] == title and event["kind"] == "test" and event["status"] == "failed",
          f"{mode}: wrong failed case")
    growth = []
    for failure in event["failures"]:
        context = failure["context"]
        check(failure["kind"] == "assertion" and len(context) >= 2
              and failure["expected"].isdecimal() and failure["actual"].isdecimal(),
              f"{mode}: unexpected failure: {failure}")
        if context[-1] in {"fresh allocations", "fresh objects", "initial objects only", "fresh cells"}:
            expected, actual = int(failure["expected"]), int(failure["actual"])
            check(actual > expected, f"{mode}: allocation count did not increase")
            growth.append((expected, actual))
    check(growth, f"{mode}: no allocation assertion failed")
    return growth


def run(kit, modes):
    tools, _ = feedback.kit_tools(kit, compiler.ROOT)
    client = kit / "bin/fai"
    project = compiler.ROOT / "compiler/perceus"
    before = rebuild.inventory(project)
    files = sources(project)
    selected = declarations(project, modes)
    output = compiler.ROOT / "target/bootstrap"
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        normal = build(tools, "default", Path(tmp), files)
        passed = verify.run_private_suites(client, project, program=normal)
        print(f"Default: {len(passed)} Fai cases passed", flush=True)
    for mode, site in selected.items():
        with tempfile.TemporaryDirectory(dir=output) as tmp:
            program = build(tools, mode, Path(tmp), files)
            path, _, name = site
            result = subprocess.run(
                [client, "--no-daemon", "--no-local", "--frozen", "--message-format=json",
                 "-C", project, "test", "--deny-focused", "--seed", "42", "--match", name, path],
                env={**os.environ, "FAI_PERCEUS_PROGRAM": str(program)}, capture_output=True, timeout=300)
            increases = detected(mode, site, result)
            totals = ", ".join(f"{before} -> {after}" for before, after in increases)
            print(f"{mode}: {name}: {totals} allocations", flush=True)
    check(before == rebuild.inventory(project), "the native workloads or tests changed during the checks")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kit", type=Path, required=True, help="private Linux x86-64 kit for this checkout")
    parser.add_argument("--control", choices=sorted(CONTROLS), action="append", help="select one or more controls")
    args = parser.parse_args()
    run(args.kit.resolve(strict=True), args.control or CONTROLS)
