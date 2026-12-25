"""Measure diagnostic, test and build latency during edits to the Fai compiler."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import tempfile
import tomllib

from bootstrap_native import check
import bootstrap_rebuild as rebuild
import bootstrap_services as services
import bootstrap_workspace as workspace
import compiler
import self_hosted


ROOT = compiler.ROOT
OPERATIONS = (("Sub", 6), ("Mul", 16), ("Shl", 32), ("Shr", 2), ("Ushr", 2))
PROBE = """module Probe
let add x y = x + y
public main : Runtime -> Unit / { Console }
let main rt = rt.console.writeLine (Int.toString (add 8 2))
"""
FAI_BACKEND = "src/codegen/ScalarMachine.fai"
FAI_COMMAND = "src/CompilerCommand.fai"
FAI_TESTS = {
    "backend": (("ScalarCodeTests", "DataTests"), "addition uses the two raw parameters"),
    "command": (("CompilerCommandTests",), "identify the compiler"),
}


def machine_info():
    status = Path("/proc/self/cgroup").read_text().splitlines()
    paths = [line[3:].lstrip("/") for line in status if line.startswith("0::")]
    limits = {}
    if paths:
        directory = Path("/sys/fs/cgroup") / paths[0]
        for name in ("cpu.max", "memory.high", "memory.max"):
            file = directory / name
            if file.is_file():
                limits[name] = file.read_text().strip()
    cpu = next((line.partition(":")[2].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                if line.startswith("model name")), platform.machine())
    return {"system": platform.platform(), "machine": platform.machine(), "cpu": cpu,
            "cpuCount": os.cpu_count(), "affinity": sorted(os.sched_getaffinity(0)), "limits": limits}


def replace_one(text, old, new):
    check(text.count(old) == 1 and new != old, f"expected one edit site: {old!r}")
    return text.replace(old, new)


def changes(task, original):
    """Interleave five distinct edits with exact repairs of the same source."""
    baseline = "identify" if task == "command" else 10
    yield "setup", original, baseline
    yield "unchanged", original, baseline
    for index, (op, result) in enumerate(OPERATIONS):
        if task == "command":
            result = f"{baseline}-{index}"
            changed = replace_one(original, '["identify"] -> Ok Identify', f'["{result}"] -> Ok Identify')
        else:
            changed = replace_one(original, '| "+" -> Machine.Add', f'| "+" -> Machine.{op}')
        yield "edit", changed, result
        if task == "diagnostics":
            yield "error", replace_one(changed, "| _ -> Machine.AtLeast", "| _ -> true"), None
        yield "repair", original, baseline


def metrics(steps, *, diagnostics=False):
    result = {}
    cases = [row["case"] for row in steps]
    cycle = ["edit", "error", "repair"] if diagnostics else ["edit", "repair"]
    check(cases == ["setup", "unchanged", *(cycle * len(OPERATIONS))], "incomplete developer edit sequence")
    original = steps[0]["input"]
    edits = {sample["input"] for sample in steps if sample["case"] == "edit"}
    check(all(sample["input"] == original for sample in steps if sample["case"] in {"unchanged", "repair"})
          and original not in edits and len(edits) == len(OPERATIONS),
          "an edit was repeated or a repair changed the original input")
    for case in sorted(set(cases) - {"setup"}):
        samples = [row["ns"] for row in steps if row["case"] == case]
        check(len(samples) == (1 if case == "unchanged" else len(OPERATIONS))
              and all(type(x) is int and x > 0 for x in samples), "missing feedback samples")
        result[case] = {"medianNs": statistics.median(samples), "minNs": min(samples),
                        "maxNs": max(samples), "count": len(samples)}
    return result


@contextmanager
def scratch(parent, revision):
    """Build only in a private checkout. No measured edit touches the working tree."""
    with tempfile.TemporaryDirectory(dir=parent, prefix="inputs-") as tmp:
        src = Path(tmp) / "source"
        src.mkdir()
        with subprocess.Popen(["git", "archive", revision], cwd=ROOT, stdout=subprocess.PIPE) as archive:
            subprocess.run(["tar", "-xf", "-"], cwd=src, stdin=archive.stdout, check=True)
            check(archive.wait() == 0, "failed to extract compiler sources")
        check(compiler.source_id(src) == compiler.source_id(ROOT)
              and rebuild.inventory(src / "compiler/src") == rebuild.inventory(ROOT / "compiler/src"),
              "source archive differs from the measured compiler")
        yield src


def kit_tools(kit, source):
    manifest = json.loads(rebuild.regular(kit / "candidate.json").read_bytes())
    client = rebuild.regular(kit / "bin/fai")
    check(manifest["client"] == compiler.file_digest(client), "different native client in kit")
    info = json.loads(subprocess.check_output([client, "build-info"], timeout=60))
    host = "x86_64-unknown-linux-gnu"
    check(compiler.host()[0] == info["target"] == host, "feedback measurements require Linux x86-64")
    sdk = kit / "sdk"
    metadata = self_hosted.validate_sdk(sdk, manifest["sdk"], host, "ci")
    binary, adapter = (kit / "libexec" / name for name in ("fai-compiler", "fai-clif-adapter"))
    expected = rebuild.digest([compiler.source_id(source), rebuild.inventory(source / "compiler/src")])
    check(info["toolBuildId"] == info["backendBuildId"] == compiler.file_digest(kit / "candidate.json")
          and info["sourceId"] == manifest["sources"] == expected
          and metadata["compiler"]["toolBuildId"] == manifest["hostToolBuildId"]
          and metadata["compiler"]["sourceId"] == compiler.source_id(source)
          and manifest["adapter"] == compiler.file_digest(adapter)
          and manifest["compiler"] == compiler.file_digest(binary), "benchmark kit and sources differ")
    tools = services.Tools(binary, adapter, sdk, info["toolBuildId"], "/usr/bin/cc", tuple(metadata["nativeFlags"]))
    return tools, manifest


def catalog(project):
    manifest = tomllib.loads((project / "fai.toml").read_text(encoding="utf-8"))
    owner = workspace.identity(manifest["package"]["name"])
    entries = {item["path"]: "E" + workspace.identity(item["name"]) for item in manifest["bin"]}
    inputs = {}
    for directory in ("src", "tests", "bench"):
        for path in sorted((project / directory).rglob("*.fai")):
            label = path.relative_to(project).as_posix()
            role = entries.get(label, "T" if directory == "tests" else "L")
            key = workspace.identity("\0".join((owner, role, label)))
            inputs[label] = key, owner, role
    check(entries.keys() <= inputs.keys() and FAI_BACKEND in inputs, "missing compiler inputs")
    return inputs


def diagnostic_result(text, key, row):
    """Check the reported byte range even when the chosen operator changes width."""
    start = text.encode().index(b"| _ -> true") + len(b"| _ -> ")
    check(any(item["code"] == "FAI3001" and item["path"] == key and item["span"] == [start, start + 4]
              for item in row["diagnostics"]), "the type error did not point at the edited branch")


def diagnostic_work(samples):
    """A new instruction name may add one lookup, even if few queries have to run."""
    cold = samples[0]
    check(cold["case"] == "setup" and 0 < cold["retained"] <= 196_608, "missing initial workspace")
    previous = cold
    for sample in samples[1:]:
        if sample["case"] == "unchanged":
            check(sample["queries"] == sample["edges"] == 0
                  and sample["revision"] == previous["revision"]
                  and sample["retained"] == previous["retained"], "unchanged request performed query work")
        else:
            check(sample["revision"] == previous["revision"] + 1
                  and 0 < sample["queries"] < cold["queries"], "expected an incremental diagnostic")
            # Rechecking every dependency in the workspace can leave execution
            # counts unchanged. Bound visits independently, including repairs.
            check(0 < sample["edges"] <= 2048,
                  f"{sample['case']}: local diagnostic visited {sample['edges']} dependency edges")
            check(cold["retained"] <= sample["retained"] <= min(196_608, cold["retained"] + len(OPERATIONS)),
                  f"{sample['case']}: unexpected workspace growth or eviction")
        previous = sample


def fai_check(tools, project, folder):
    """Transfer one changed file in a complete package snapshot, as an editor does."""
    work = folder / "work"
    roles = catalog(project)
    source = (project / FAI_BACKEND).read_text(encoding="utf-8")
    samples = []
    answers = {}
    with services.session(lambda _, mode, path: tools("workspace", mode, path), work) as process:
        ready, _ = services.exchange(process, "cancel", [])
        check(ready["ok"], "workspace initialization failed")
        for label, text, _ in changes("diagnostics", source):
            frame = ["fai-workspace-1", "check", ""]
            for name, (key, owner, role) in roles.items():
                changed = label == "setup" or (name == FAI_BACKEND and label != "unchanged")
                if changed:
                    data = text.encode() if name == FAI_BACKEND else (project / name).read_bytes()
                    (work / f"{key}.fai").write_bytes(data)
                frame.extend(["source", key, "read" if changed else "keep", owner, role, "selected",
                              "name", key, name, "package:" + owner + ":"])
            (work / "request").write_bytes("\0".join([*frame, "end"]).encode())
            row, elapsed = services.exchange(process, "request", [], timeout=600)
            ok = label != "error"
            check(row["schemaVersion"] == 1 and row["ok"] == ok == (not row["diagnostics"]),
                  f"{label}: incorrect diagnostic response")
            if not ok:
                diagnostic_result(text, roles[FAI_BACKEND][0], row)
            answer = [row["diagnostics"], row["warnings"]]
            key = rebuild.digest(answer)
            answers[key] = answer
            check(not ok or not samples or key == samples[0]["answer"], "inconsistent successful diagnostics")
            samples.append({"case": label, "ns": elapsed, "ok": ok, "queries": row["executions"],
                            "edges": row["edges"], "retained": row["retained"], "revision": row["revision"],
                            "input": rebuild.digest(text), "answer": key})
    diagnostic_work(samples)
    return {"files": len(roles), "answers": answers, "samples": samples}


def fai_session(tools, project, folder, operation, task):
    files = services.compiler_files(project.parent)
    path = project / (FAI_COMMAND if task == "command" else FAI_BACKEND)
    original = path.read_text(encoding="utf-8")
    names, assertion = FAI_TESTS[task]
    selection = []
    if operation == "test":
        files = [*(project / "tests" / f"{name}.fai" for name in names), *files]
        selection = ["--filter", assertion, "--timeout-ms", "180000", "--discovery-ms", "300000"]
    samples = []
    probe = folder / "Probe.fai"
    probe.write_text(PROBE, encoding="utf-8")
    try:
        with services.session(tools, folder / "work") as process:
            for index, (case, text, expected) in enumerate(changes(task, original)):
                if case != "unchanged":
                    path.write_text(text, encoding="utf-8")
                row, elapsed = services.exchange(process, operation, [*selection, *files],
                                               timeout=1200, limit=1 << 27)
                sample = {"case": case, "ns": elapsed, "input": rebuild.digest(text)}
                if operation == "test":
                    services.worker(row)
                    compilation = row["compilation"]
                    [event] = row["results"]
                    check(event["name"] == assertion and row["ok"] == (case != "edit")
                          and event["code"] == ("FAI6009" if case == "edit" else ""),
                          "the intended Fai test did not fail and recover")
                    sample.update(status=event["status"], test=event, discovery=row.get("discoveryUnits", {}))
                else:
                    compilation = services.validated(row)
                    check(row["ok"], "compiler edit failed to build")
                    program = Path(row["program"])
                    check(program.parent.parent == folder / "work", "unexpected build output")
                    try:
                        if task == "command":
                            identity = json.loads(subprocess.check_output([program, expected], timeout=30))
                            check(identity == {"schemaVersion": 1, "compiler": "fai-boot"}, "stale command")
                        else:
                            candidate = services.Tools(program, tools.adapter, tools.sdk, tools.identity,
                                                       tools.linker, tools.flags)
                            result = candidate.run(folder / f"probe-{index}", probe)
                            check(result["ok"] and result["stdout"] == f"{expected}\n" and not result["stderr"],
                                  "the edited Fai compiler selected the wrong instruction")
                        changed = [item["name"] for item in row["objects"] if not item["hit"]]
                        expected_unit = "ScalarMachine.binary" if task == "backend" else "CompilerCommand.parse"
                        if case != "setup":
                            check(changed == ([expected_unit] if case == "edit" else []),
                                  f"unexpected emitted units after {case}: {changed[:8]}")
                        sample.update(executable=compiler.file_digest(program), emitted=len(changed),
                                      changed=changed[:8], answer=expected)
                    finally:
                        program.unlink()
                work = compilation["work"]
                check(compilation["ok"] and work["evictions"] == 0, "failed or evicting Fai compilation")
                check(case != "unchanged" or work["executions"] == 0, "unchanged source recomputed")
                check(case != "edit" or work["inference"] == 1, "edit escaped its inference group")
                sample.update(queries=work["executions"], inference=work["inference"],
                              evictions=work["evictions"], retained=compilation["retained"])
                samples.append(sample)
    finally:
        path.write_text(original, encoding="utf-8")
    if operation == "build":
        check(all(row["executable"] == samples[0]["executable"] for row in samples if row["case"] == "repair"),
              "repair did not restore the Fai compiler executable")
    return {"files": len(files), "path": path.relative_to(project).as_posix(), "samples": samples}
