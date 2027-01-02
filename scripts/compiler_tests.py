#!/usr/bin/env python3
"""Exercise one installed Fai compiler against independent source and native assertions."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

import bootstrap_costs
import bootstrap_native as native
from bootstrap_native import check
import bootstrap_services as services
import bootstrap_verify as verify
import bootstrap_workspace as workspace
import compiler
import self_hosted


ROOT = compiler.ROOT


def cli(client, project, *args):
    command = [client, "--no-daemon", "--no-local", "--frozen", "--message-format=json",
               "-C", project, *args]
    response = subprocess.run(command, capture_output=True, timeout=900)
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
    cases = verify.run_private_suites(client, project, program=program, junit=junit)
    print(f"{project.name}: {len(cases):,} named Fai tests passed", flush=True)


def standard_sites(directory):
    """The standard library uses authenticated module keys in its worker reports."""
    sites = {}
    for path, start, kind in verify.source_contracts(directory):
        site = ("\0standard:" + path.stem, start)
        check(site not in sites, f"duplicate library site in {path}")
        sites[site] = kind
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


def check_sample_tests(report):
    """Require examples, properties and named tests, with just the documented skip."""
    summary = report["summary"]
    kinds = Counter(event["kind"] for event in report["events"])
    statuses = Counter(event["status"] for event in report["events"])
    skipped = [event.get("reason") for event in report["events"] if event["status"] == "skipped"]
    check(report["ok"] and summary["total"] == len(report["events"])
          and summary["examples"] == kinds["example"] >= 159 and summary["properties"] == kinds["forall"] >= 22
          and summary["named"] == kinds["test"] >= 4 and summary["skipped"] == 1
          and statuses == {"passed": summary["passed"], "skipped": 1}
          and summary["filteredOut"] == 0 and skipped == ["demonstrates an intentional skip"],
          "incomplete language sample results")


def samples(client, project, junit):
    project.mkdir()
    for source in (ROOT / "samples").glob("*.fai"):
        shutil.copyfile(source, project / source.name)
    check(not cli(client, project, "fmt", "--check")["changed"], "language samples need formatting")
    check(cli(client, project, "check", "--no-examples")["ok"], "language sample check failed")
    report = cli(client, project, "test", "--seed", "42", "--count", "128", "--deny-focused", "--junit", junit)
    check_sample_tests(report)
    print(f"Language samples: {report['passed']} passed, one documented skip", flush=True)
    # These projects have independent module scopes. The published-json
    # sample is tied to a released dependency that supports 0.1 and 0.2.
    for name in ("algorithms", "store", "opaque_aliases", "package_imports"):
        source = ROOT / "samples" / name
        copied = project.parent / name
        for file in source.rglob("*"):
            if ".fai" in file.relative_to(source).parts:
                continue
            if file.is_file() and (file.suffix == ".fai" or file.name == "fai.toml"):
                destination = copied / file.relative_to(source)
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(file, destination)
        if name == "package_imports":
            subprocess.run([client, "--no-daemon", "--no-local", "--offline", "-C", copied, "resolve"],
                           check=True, stdout=subprocess.DEVNULL, timeout=120)
        check(not cli(client, copied, "fmt", "--check")["changed"], f"{name}: samples need formatting")
        result = cli(client, copied, "test", "--seed", "42", "--count", "128", "--deny-focused",
                     "--junit", junit.with_name(f"samples-{name}.xml"))
        expected = Counter(kind for _, _, kind in verify.source_contracts(copied))
        executed = Counter(event["kind"] for event in result["events"] if event["status"] == "passed")
        check(result["ok"] and not result["focused"] and not result["summary"]["filteredOut"]
              and result["passed"] == result["total"] == sum(expected.values()) > 0 and executed == expected,
              f"{name}: missing sample contracts")
        print(f"{name}: {result['passed']} sample contracts passed", flush=True)


def transfers(client, work):
    """Run known answers under one and two workers, including the negative input."""
    for name, args, expected in (
        ("HigherOrderNumbers", ["unary", "partial", "binary", "unknown"], "ok:ok:ok:wrong\n"),
        ("OptionalCallbacks", ["λ"], "force\ndirect\npiped\nforce\ninput\nmap\nbind\nskip\noptional:ok\n"),
        ("RuntimeTransfer", ["λ", "runtime"], "calls:suspension:buffers:fields:keys:tables:startup\n"),
        ("HttpsReads", [], "15360:15360\n"),
        ("JsonDocuments", [], "documents:ok\n"),
        ("HttpListenerExit", [], "error:error:cancelled\n"),
        ("DelayedResponses", [], "checked\n"),
        ("HttpIdleWrites", [], "readers:ok\n"),
        ("SharedListeners", [], "shared\n" if sys.platform == "linux" else "TCP port sharing requires Linux\n"),
    ):
        project = work / name
        project.mkdir()
        source = name + ".fai"
        shutil.copyfile(ROOT / "bootstrap/fixtures/compatibility" / source, project / source)
        image = project / ("transfer" + client.suffix)
        build = cli(client, project, "build", source, "--out", image)
        check(build["ok"] and Path(build["artifact"]).samefile(image), f"{name}: missing native executable")
        for count in (1, 2):
            env = {**os.environ, "FAI_WORKERS": str(count)}
            for command in ([client, "--no-daemon", "--no-local", "--frozen", "-C", project,
                             "run", source, "--", *args], [image, *args]):
                response = subprocess.run(command, env=env, cwd=project, capture_output=True, timeout=180)
                check(response.returncode == 0 and not response.stderr
                      and response.stdout.replace(b"\r\n", b"\n") == expected.encode(),
                      f"{name}, {count} workers: {response.stdout[:250]!r} {response.stderr[:500]!r}")
        print(f"{name}: JIT and AOT passed with one and two workers", flush=True)


def controls(client, kit, info, work):
    """Inspect emitted instructions and measure the effect of one disabled optimization."""
    check(info["target"] == "x86_64-unknown-linux-gnu", "instruction controls require Linux x86-64")
    sdk = kit / "sdk"
    metadata = json.loads((sdk / "manifest.json").read_bytes())
    tools = services.Tools(kit / "libexec/fai-compiler", kit / "libexec/fai-clif-adapter", sdk,
                           info["toolBuildId"], "/usr/bin/cc", tuple(metadata["nativeFlags"]))
    for name, (expected, control) in verify.CASES.items():
        source = ROOT / "bootstrap/fixtures/qualification" / (name + ".fai")
        verify.check_run(client, source, expected)
        with tempfile.TemporaryDirectory(dir=work) as folder:
            enabled = verify.native(tools, Path(folder) / "normal", source, expected)
            disabled = verify.native(tools, Path(folder) / "control", source, expected, control)
            verify.controls(name, enabled, disabled)
        print(f"{name}: {enabled['counters']['allocations']:,} allocations; "
              f"{control}: {disabled['counters']['allocations']:,}", flush=True)


def timed(label, check, *args):
    start = time.monotonic()
    check(*args)
    print(f"Timing: {label} {time.monotonic() - start:.1f}s", flush=True)


def syntax_storage(query):
    """Keep shared cursor conversion and syntax revalidation bounded."""
    def measure(mode):
        run = subprocess.run([query, mode], capture_output=True, timeout=60, check=True,
                             env={**os.environ, "FAI_REPORT_ALLOCATIONS": "1"})
        check(run.stdout.strip() == b"ok", f"unexpected {mode} result: {run.stdout!r}")
        return services.allocation_window(run.stderr)

    arena = measure("arena")
    check(arena["allocations"] == 1 and arena["arrayCopies"] == 0
          and arena["finalLiveObjects"] == arena["baselineLiveObjects"]
          and arena["finalLiveBytes"] == arena["baselineLiveBytes"],
          f"expected only the result buffer when finishing a shared cursor: {arena}")
    for mode in ("scan", "revalidate"):
        scan = measure(mode)
        # Allow the trace and rebuilt dependency index, well below even the
        # 2,049 slots of a second expression array.
        check(scan["finalLiveBytes"] <= scan["baselineLiveBytes"] + 8192
              and scan["finalLiveObjects"] <= scan["baselineLiveObjects"] + 128,
              f"{mode} retained extra syntax after a comment edit: {scan}")


def execution(client, kit, info, work, junit):
    """Exercise generated programs and query behavior independently of the compiler's own suite."""
    project = ROOT / "compiler"
    measure = work / ("measure" + client.suffix)
    cli(client, project / "perceus", "build", "--bin", "measure", "--out", measure)
    timed("ownership", suite, client, project / "perceus", junit / "perceus.xml", measure)
    timed("standard library", standard, kit, info, work / "standard")
    timed("samples", samples, client, work / "samples", junit / "samples.xml")
    timed("native transfers", transfers, client, work)
    with self_hosted.link_environment(info["target"], os.environ):
        linker = os.environ["FAI_LINKER"] if client.suffix else shutil.which(os.environ.get("CC", "cc"))
        check(linker, "native linker unavailable")
        edits = workspace.qualify(client, work / "workspace", linker, info)
    print(f"Incremental workspace: {edits['warm']} in-memory and {edits['disk']} disk hits", flush=True)
    query = work / ("query-work" + client.suffix)
    cli(client, project, "build", "--bin", "query-work", "--out", query)
    syntax_storage(query)
    native.query_series(query, False)
    native.query_series(query, True)
    print("Query counts and storage verified through 10,000 edits", flush=True)


def run(client, full, group="all"):
    client = client.resolve(strict=True)
    kit = client.parent.parent
    info = native.run_json([client, "build-info"])
    check(info.get("selfHosted") and info["debugAssertions"] is True
          and info["target"] == compiler.host()[0] and info["sourceId"] == self_hosted.sources(ROOT),
          "expected an assertion-enabled installation for the current checkout")
    self_hosted.verify_identity(kit, info)
    parent = os.environ.get("RUNNER_TEMP")
    with tempfile.TemporaryDirectory(prefix="fai-checks-", dir=parent) as directory:
        work = Path(directory).resolve()
        junit = (Path(parent) if parent else work) / "fai-junit"
        junit.mkdir(parents=True, exist_ok=True)
        if group in ("all", "execution"):
            timed("execution checks", execution, client, kit, info, work, junit)
        if group in ("all", "compiler"):
            timed("compiler tests", suite, client, ROOT / "compiler", junit / "compiler.xml")
        if full:
            timed("instruction controls", controls, client, kit, info, work)
            timed("allocation controls", bootstrap_costs.run, kit, bootstrap_costs.CONTROLS)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, default=os.environ.get("FAI_BOOTSTRAP_TEST_CLIENT"))
    parser.add_argument("--group", choices=("all", "compiler", "execution"), default="all")
    parser.add_argument("--controls", action="store_true", help="also run the Linux x86-64 native controls")
    options = parser.parse_args()
    if not options.fai:
        parser.error("supply --fai or set FAI_BOOTSTRAP_TEST_CLIENT to the assembled client")
    run(options.fai, options.controls, options.group)
