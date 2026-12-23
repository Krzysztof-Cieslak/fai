#!/usr/bin/env python3
"""Time the same public client commands and compiler-source edits in two persistent daemons."""

import argparse
from copy import deepcopy
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

import bootstrap
import bootstrap_compatibility as compatibility
import bootstrap_feedback as feedback
import bootstrap_measure as measure
from bootstrap_native import check
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import compiler


TITLE = feedback.FAI_TESTS["backend"][1]
COMMANDS = {
    "check": ["check", "--no-examples", "tests"],
    "test": ["test", "--seed", "42", "--count", "128", "--max-size", "100", "--match", TITLE,
             "--deny-focused", "tests/ScalarCodeTests.fai"],
    "build": ["build", "--bin", "fai-boot", "--out", "../rebuilt"],
}


def order(task, index):
    """Alternate within each cycle and reverse the starting side for the next edit."""
    width = 3 if task == "check" else 2
    turn = index if index < 2 else sum(divmod(index - 2, width))
    return ["rust", "fai"] if turn % 2 == 0 else ["fai", "rust"]


def fails(task, stage):
    return stage == "error" or (task == "test" and stage == "edit")


def validate(task, stage, text, reply):
    """Keep the original JSON; elapsed time is the only excluded response field."""
    failed = fails(task, stage)
    row = compatibility.normalize(deepcopy(reply), task)
    check(row["ok"] is (not failed) and len(row["diagnostics"]) == int(failed), "incorrect command outcome")
    if task == "check" and failed:
        error, = row["diagnostics"]
        site = error["primary"]
        start = text.encode().index(b"| _ -> true") + len(b"| _ -> ")
        check(error["code"] == "FAI3001" and site["file"] == feedback.FAI_BACKEND
              and (site["byteStart"], site["byteEnd"]) == (start, start + 4), "wrong compiler diagnostic")
    elif task == "test":
        event, = row["events"]
        check(row["total"] == 1 and row["passed"] == int(not failed) and row["summary"]["failed"] == int(failed)
              and event["source"]["file"] == "tests/ScalarCodeTests.fai" and event["path"][-1] == TITLE
              and event["kind"] == "test" and event["status"] == ("failed" if failed else "passed")
              and ("failures" in event) == failed, "wrong compiler test")
        if failed:
            error, = row["diagnostics"]
            issue, = event["failures"]
            check(error["code"] == "FAI6009" and issue["kind"] == "assertion"
                  and issue["message"] == "let f x y = x + y" and issue["expected"] == "true"
                  and issue["actual"] == "false", "the edited instruction did not fail its assertion")
    elif task == "build":
        check(Path(row["artifact"]).name == "rebuilt", "unexpected output path")
    return row


def identities(root, kit):
    head = portable.source_revision(root)
    _, installed = feedback.kit_tools(kit, root)
    tools = {"rust": kit.parent / "host-tools/fai", "fai": kit / "bin/fai"}
    hashes = {key: compiler.file_digest(rebuild.regular(path)) for key, path in tools.items()}
    info = {key: json.loads(portable.command([tool, "build-info"]).stdout) for key, tool in tools.items()}
    native = json.loads(rebuild.regular(kit.parent / "native.json").read_bytes())
    check(native["commit"] == head and native["manifest"] == installed
          and info == {"rust": native["host"], "fai": native["client"]}
          and native["inputs"] == rebuild.inventory(root / "compiler/src")
          and info["rust"]["sourceId"] == compiler.source_id(root)
          and info["rust"]["toolBuildId"] != info["fai"]["toolBuildId"], "different native comparison inputs")
    return tools, {"revision": head, "installation": installed, "binaries": hashes, "tools": info}


def status(tool, info, project, env):
    result = compatibility.process([tool, "--no-local", "--frozen", "-C", project, "daemon", "status"],
                                   project, env)
    match = re.search(rb"pid (\d+)", result.stdout)
    check(match and not result.stderr and info["toolBuildId"].encode() in result.stdout,
          "the client must use its own live daemon")
    return {"pid": int(match[1]), "reply": result.stdout.decode()}


def verify_build(kit, parent, program, env, expected):
    """Exercise each rebuilt compiler outside the timed interval."""
    work = parent / "probe"
    report = compatibility.process([program, "program", "run", "default", kit / "libexec/fai-clif-adapter",
                                    work, kit / "sdk", parent / "Probe.fai"], parent, env, timeout=600)
    row = json.loads(report.stdout)
    check(not report.stderr and row["ok"] and row["stdout"] == f"{expected}\n" and not row["stderr"],
          "stale arithmetic in rebuilt compiler")
    if work.is_dir():
        shutil.rmtree(work)
    return {"executable": compiler.file_digest(program), "answer": row["stdout"]}


def compare(task, kit, tools, info, jobs, parent):
    project = parent / "compiler"
    compatibility.copy_compiler(project)
    inputs = rebuild.inventory(project)
    source = project / feedback.FAI_BACKEND
    original = source.read_text(encoding="utf-8")
    probe = parent / "Probe.fai"
    compatibility.write(probe, feedback.PROBE)
    program = parent / "rebuilt"
    environments = {}
    for name in tools:
        home = parent / name
        home.mkdir()
        env = {**compatibility.environment(home), "HOME": str(home), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8",
               "FAI_WORKERS": str(jobs), "RAYON_NUM_THREADS": str(jobs),
               "FAI_TEST_TIMEOUT_MS": "300000", "FAI_TEST_DISCOVERY_TIMEOUT_MS": "300000"}
        endpoint = Path(env["FAI_RUNTIME_DIR"]) / "fai" / ("0" * 16 + "-" + info[name]["version"] + "-" + "0" * 16 + ".sock")
        check(len(os.fsencode(endpoint)) < 108, "use a shorter scratch path for daemon sockets")
        environments[name] = env

    def daemons():
        ids = {k: status(tool, info[k], project, environments[k]) for k, tool in tools.items()}
        check(ids["rust"]["pid"] != ids["fai"]["pid"], "shared daemon")
        return ids

    args = COMMANDS[task]
    samples = []
    trial = {"inputs": inputs, "arguments": args, "samples": samples}
    sequence = feedback.changes("fai", "diagnostics" if task == "check" else "backend", original)
    try:
        for index, (stage, text, expected) in enumerate(sequence):
            if stage not in ("setup", "unchanged"):
                compatibility.write(source, text)
            sample = {"case": stage, "input": rebuild.digest(text), "order": order(task, index), "runs": {}}
            results = {}
            for name in sample["order"]:
                program.unlink(missing_ok=True)
                env = environments[name]
                command = [tools[name], "--no-local", "--frozen", "-C", project, "--message-format=json", *args]
                start = time.perf_counter_ns()
                ran = compatibility.process(command, project, env, status=int(fails(task, stage)), timeout=1200)
                elapsed = time.perf_counter_ns() - start
                check(not ran.stderr and source.read_bytes() == text.encode(), "stderr or modified input")
                reply = json.loads(ran.stdout)
                results[name] = validate(task, stage, text, reply)
                record = {"ns": elapsed, "status": ran.returncode, "json": reply}
                if task == "build":
                    record.update(verify_build(kit, parent, rebuild.regular(program), env, expected))
                    if samples:
                        initial = samples[0]["runs"][name]["executable"]
                        check((record["executable"] == initial) == (stage != "edit"), "incorrect rebuild or repair")
                sample["runs"][name] = record
            compatibility.equal(f"{task}: {stage}", results["rust"], results["fai"])
            samples.append(sample)
            if not index:
                trial["before"] = daemons()
        trial["after"] = daemons()
        for key in tools:
            check(trial["before"][key]["pid"] == trial["after"][key]["pid"], f"{key} daemon restarted")
    finally:
        compatibility.write(source, original)
        for key, tool in tools.items():
            subprocess.run([tool, "--no-local", "--offline", "-C", project, "daemon", "stop"],
                           cwd=project, env=environments[key], capture_output=True, timeout=90)
    check(rebuild.inventory(project) == inputs and probe.read_bytes() == feedback.PROBE.encode(), "inputs changed")
    trial["metrics"] = {
        name: feedback.metrics([{"case": row["case"], "input": row["input"], "ns": row["runs"][name]["ns"]}
                                for row in samples], diagnostics=task == "check") for name in tools}
    return trial


def run(kit, jobs, scratch):
    check(jobs > 0, "positive worker count required")
    tools, inputs = identities(compiler.ROOT, kit)
    output = rebuild.new_run(bootstrap.OUT, "client-feedback")
    print(f"Public command observations: {output}", flush=True)
    record = {**inputs, "jobs": jobs, "machine": measure.machine_info(), "runner": compiler.file_digest(Path(__file__)),
              "edits": compiler.file_digest(Path(feedback.__file__)), "results": {}}
    for task in COMMANDS:
        with tempfile.TemporaryDirectory(dir=scratch, prefix="cli-") as tmp:
            trial = compare(task, kit, tools, inputs["tools"], jobs, Path(tmp).resolve())
        path = output / (task + ".json")
        rebuild.write(path, trial)
        record["results"][task] = {"sha256": compiler.file_digest(path), "metrics": trial["metrics"]}
        print(f"{task}: " + ", ".join(f"{name} {stats['edit']['medianNs'] / 1e6:.1f} ms"
                                      for name, stats in trial["metrics"].items()), flush=True)
    check(identities(compiler.ROOT, kit)[1] == inputs, "compiler or source changed during measurements")
    rebuild.write(output / "summary.json", record)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kit", type=Path, help="relocated candidate beside native.json and host-tools/")
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--scratch", type=Path, help="short temporary directory for daemon sockets")
    options = parser.parse_args()
    run(options.kit.resolve(strict=True), options.jobs, options.scratch)
