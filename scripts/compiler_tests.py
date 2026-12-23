#!/usr/bin/env python3
"""Exercise one installed Fai compiler against independent source and native assertions."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

import bootstrap_compatibility as compatibility
import bootstrap_costs
import bootstrap_native as native
from bootstrap_native import check
import bootstrap_services as services
import bootstrap_verify as verify
import bootstrap_workspace as workspace
import compiler
import self_hosted


ROOT = compiler.ROOT


def cli(client, project, *args, env=None, timeout=900):
    command = [client, "--no-daemon", "--no-local", "--frozen", "--message-format=json",
               "-C", project, *args]
    response = subprocess.run(command, env=env, capture_output=True, timeout=timeout)
    if response.returncode or response.stderr:
        print(response.stderr.decode(errors="replace")[-5000:], file=sys.stderr)
        print(response.stdout.decode(errors="replace")[-5000:], file=sys.stderr)
        raise ValueError(f"{project.name}: {args[0]} exited {response.returncode}")
    return json.loads(response.stdout)


def suite(client, project, junit, program=None):
    """Check discovery against source locations as well as the runner's own summary."""
    formatted = cli(client, project, "fmt", "--check")
    check(not formatted["changed"] and not formatted["diagnostics"], f"noncanonical {project}")
    checked = cli(client, project, "check", "--no-examples")
    check(checked["ok"] and not checked["diagnostics"], f"failed to check {project}")
    env = {**os.environ, "FAI_TEST_DISCOVERY_TIMEOUT_MS": "300000"}
    if program is not None:
        env["FAI_PERCEUS_PROGRAM"] = str(program)
    report = cli(client, project, "test", "--deny-focused", "--seed", "42", "--count", "128",
                 "--max-size", "100", "--junit", junit, "tests", env=env, timeout=7200)
    cases = verify.private_cases(project, report)
    print(f"{project.name}: {len(cases):,} named Fai tests passed", flush=True)


def standard_sites(directory):
    """Read the exact UTF-8 byte offset of every top-level library contract."""
    sites = {}
    for path in sorted(directory.rglob("*.fai")):
        for declaration in re.finditer(rb"^(example|forall)(?=:| )", path.read_bytes(), re.M):
            site = ("\0standard:" + path.stem, declaration.start())
            check(site not in sites, f"duplicate library site in {path}")
            sites[site] = declaration[1].decode()
    return sites


def check_standard(report, sites):
    check(report.get("schemaVersion") == 1 and report.get("ok") and report["compilation"]["ok"]
          and not report["compilation"]["diagnostics"] and not report["focused"]
          and report["filtered"] == 0 and report["seed"] == 42 and report["trials"] == 128
          and report["maxSize"] == 100, f"standard library tests failed: {str(report.get('error', ''))[:500]}")
    seen = set()
    for row in report["results"]:
        site = row["path"], row["span"][0]
        check(site not in seen and sites.get(site) == row["kind"] and row["status"] == "passed"
              and not row["code"] and not row["failures"] and row["termination"] is None,
              f"invalid, repeated or failing library contract: {row}")
        seen.add(site)
    check(seen == sites.keys() and {"example", "forall"} == set(sites.values()),
          f"missing standard library contracts: {sorted(sites.keys() - seen)[:5]}")
    return Counter(sites.values())


def standard(kit, info, work):
    suffix = ".exe" if "windows" in info["target"] else ""
    args = [kit / "libexec" / ("fai-compiler" + suffix), "program", "--target", info["target"],
            "test-std", kit / "libexec" / ("fai-clif-adapter" + suffix), work, kit / "sdk"]
    report = native.run_json(args, timeout=3600)
    if not report.get("ok"):
        print([r for r in report.get("results", []) if r.get("status") != "passed"][:10],
              file=sys.stderr)
        print(report.get("compilation", {}).get("diagnostics", [])[:10], file=sys.stderr)
    counts = check_standard(report, standard_sites(ROOT / "std"))
    print(f"Standard library: {counts['example']} examples and {counts['forall']} properties passed", flush=True)


def samples(client, project, junit):
    project.mkdir()
    for source in (ROOT / "samples").glob("*.fai"):
        shutil.copyfile(source, project / source.name)
    check(not cli(client, project, "fmt", "--check")["changed"], "language samples need formatting")
    check(cli(client, project, "check", "--no-examples")["ok"], "language sample check failed")
    report = cli(client, project, "test", "--seed", "42", "--count", "128", "--deny-focused", "--junit", junit)
    compatibility.check_sample_tests(report)
    print(f"Language samples: {report['passed']} passed, one documented skip", flush=True)


def controls(client, kit, info, work):
    """Inspect emitted instructions and measure the effect of one disabled optimization."""
    check(info["target"] == "x86_64-unknown-linux-gnu", "instruction controls require Linux x86-64")
    sdk = kit / "sdk"
    metadata = json.loads((sdk / "manifest.json").read_bytes())
    tools = services.Tools(kit / "libexec/fai-compiler", kit / "libexec/fai-clif-adapter", sdk,
                           info["toolBuildId"], "/usr/bin/cc", tuple(metadata["nativeFlags"]))
    for name, (expected, control) in verify.CASES.items():
        source = ROOT / "bootstrap/fixtures/qualification" / (name + ".fai")
        verify.seed_run(client, source, expected)
        with tempfile.TemporaryDirectory(dir=work) as folder:
            enabled = verify.native(tools, Path(folder) / "normal", source, expected)
            disabled = verify.native(tools, Path(folder) / "control", source, expected, control)
            verify.controls(name, enabled, disabled)
        print(f"{name}: {enabled['counters']['allocations']:,} allocations; "
              f"{control}: {disabled['counters']['allocations']:,}", flush=True)


def run(client, full):
    client = client.resolve(strict=True)
    kit = client.parent.parent
    info = native.run_json([client, "build-info"])
    check(info.get("selfHosted") and info["debugAssertions"] is True
          and info["target"] == compiler.host()[0] and info["sourceId"] == self_hosted.sources(ROOT),
          "expected an assertion-enabled installation for the current checkout")
    self_hosted.verify_identity(kit, info)
    project = ROOT / "compiler"
    parent = os.environ.get("RUNNER_TEMP")
    with tempfile.TemporaryDirectory(prefix="fai-tests-", dir=parent) as directory:
        work = Path(directory).resolve()
        junit = (Path(parent) if parent else work) / "fai-junit"
        junit.mkdir(parents=True, exist_ok=True)
        suffix = client.suffix
        measure = work / ("measure" + suffix)
        cli(client, project / "perceus", "build", "--bin", "measure", "--out", measure)
        suite(client, project / "perceus", junit / "perceus.xml", measure)
        standard(kit, info, work / "standard")
        samples(client, work / "samples", junit / "samples.xml")
        with self_hosted.link_environment(info["target"], os.environ):
            linker = os.environ["FAI_LINKER"] if suffix else shutil.which(os.environ.get("CC", "cc"))
            check(linker, "native linker unavailable")
            edits = workspace.qualify(client, work / "workspace", linker, info)
        print(f"Incremental workspace: {edits['warm']} in-memory and {edits['disk']} disk hits", flush=True)
        query = work / ("query-work" + suffix)
        cli(client, project, "build", "--bin", "query-work", "--out", query)
        native.query_series(query, False)
        native.query_series(query, True)
        print("Query counts and storage verified through 10,000 edits", flush=True)
        suite(client, project, junit / "compiler.xml")
        if full:
            controls(client, kit, info, work)
            bootstrap_costs.run(kit, bootstrap_costs.CONTROLS)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, default=os.environ.get("FAI_BOOTSTRAP_TEST_CLIENT"))
    parser.add_argument("--controls", action="store_true", help="also run the Linux x86-64 native controls")
    options = parser.parse_args()
    if not options.fai:
        parser.error("supply --fai or set FAI_BOOTSTRAP_TEST_CLIENT to the assembled client")
    run(options.fai, options.controls)
