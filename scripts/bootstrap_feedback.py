#!/usr/bin/env python3
"""Compare real compiler implementation edits in a warm Fai session and incremental Cargo."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import tempfile
import time
import tomllib

import bootstrap
import bootstrap_measure as measure
from bootstrap_native import check
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import bootstrap_scalar as scalar
import bootstrap_services as services
import bootstrap_workspace as workspace
import compiler


ROOT = compiler.ROOT
OPERATIONS = (("Sub", "isub", 6), ("Mul", "imul", 16), ("Shl", "ishl", 32),
              ("Shr", "sshr", 2), ("Ushr", "ushr", 2))
PROBE = """module Probe
let add x y = x + y
public main : Runtime -> Unit / { Console }
let main rt = rt.console.writeLine (Int.toString (add 8 2))
"""
FAI_BACKEND = "src/codegen/ScalarMachine.fai"
FAI_COMMAND = "src/CompilerCommand.fai"
RUST_BACKEND = "crates/fai-codegen/src/emit.rs"
RUST_COMMAND = "crates/fai-cli/src/cli.rs"
RUST_TESTS = {
    "backend": ("fai-codegen", "tests::integer_add_is_a_bare_native_op_on_raw_operands"),
    "command": ("fai-cli", "tests::build_info_reports_the_complete_identity_without_a_workspace"),
}
FAI_TESTS = {
    "backend": (("ScalarCodeTests", "DataTests"), "addition uses the two raw parameters"),
    "command": (("CompilerCommandTests",), "identify the compiler"),
}
COMPARISONS = (
    ("diagnostics", "check-backend", "Backend diagnostics, Rust backend crate"),
    ("diagnostics", "check-cli", "Backend diagnostics, Rust CLI graph"),
    ("test-backend", "test-backend", "Backend edit to one instruction test"),
    ("build-backend", "build-backend", "Backend edit to linked compiler"),
    ("test-command", "test-command", "Command spelling edit to one test"),
    ("build-command", "build-command", "Command spelling edit to linked compiler"),
)


def replace_one(text, old, new):
    check(text.count(old) == 1 and new != old, f"expected one edit site: {old!r}")
    return text.replace(old, new)


def changes(language, task, original):
    """Both implementations receive the same five operator substitutions and repairs."""
    rust = language == "rust"
    baseline = 10 if task != "command" else "build-info" if rust else "identify"
    yield "setup", original, baseline
    yield "unchanged", original, baseline
    for index, (fai, op, result) in enumerate(OPERATIONS):
        if task == "command":
            result = f"{baseline}-{index}"
            if rust:
                changed = replace_one(original, "    BuildInfo,",
                                      f'    #[command(name = "{result}")]\n    BuildInfo,')
            else:
                changed = replace_one(original, '["identify"] -> Ok Identify', f'["{result}"] -> Ok Identify')
        elif rust:
            anchor = "FitsOp::Add => self.builder.ins().iadd(xa, xb),"
            changed = replace_one(original, anchor, anchor.replace("iadd", op))
        else:
            changed = replace_one(original, '| "+" -> Machine.Add', f'| "+" -> Machine.{fai}')
        yield "edit", changed, result
        if task == "diagnostics":
            if rust:
                broken = replace_one(changed, anchor.replace("iadd", op), "FitsOp::Add => true,")
            else:
                broken = replace_one(changed, "| _ -> Machine.AtLeast", "| _ -> true")
            yield "error", broken, None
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
    metadata = bootstrap.validate_sdk(sdk, manifest["sdk"], host, "ci")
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
    with scalar.session(lambda _, mode, path: tools("workspace", mode, path), work) as process:
        ready, _ = scalar.exchange(process, "cancel", [])
        check(ready["ok"], "workspace initialization failed")
        for label, text, _ in changes("fai", "diagnostics", source):
            frame = ["fai-workspace-1", "check", ""]
            for name, (key, owner, role) in roles.items():
                changed = label == "setup" or (name == FAI_BACKEND and label != "unchanged")
                if changed:
                    data = text.encode() if name == FAI_BACKEND else (project / name).read_bytes()
                    (work / f"{key}.fai").write_bytes(data)
                frame.extend(["source", key, "read" if changed else "keep", owner, role, "selected",
                              "name", key, name, "package:" + owner + ":"])
            (work / "request").write_bytes("\0".join([*frame, "end"]).encode())
            row, elapsed = scalar.exchange(process, "request", [], timeout=600)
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
        with scalar.session(tools, folder / "work") as process:
            for index, (case, text, expected) in enumerate(changes("fai", task, original)):
                if case != "unchanged":
                    path.write_text(text, encoding="utf-8")
                row, elapsed = scalar.exchange(process, operation, [*selection, *files],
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
                    compilation = scalar.validated(row)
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
                            result = candidate.worker("run", folder / f"probe-{index}", [probe])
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


def rust_action(operation, task):
    args = ["cargo", operation, "--locked", "--offline"]
    if operation == "test":
        package, test = RUST_TESTS[task]
        return [*args, "-p", package, "--lib", test, "--", "--exact"]
    if operation == "check" and task == "backend":
        return [*args, "-p", "fai-codegen", "--lib"]
    return [*args, "-p", "fai-cli", "--bin", "fai"]


def rust_loop(src, operation, task, env):
    command = rust_action(operation, task)
    path = src / (RUST_COMMAND if task == "command" else RUST_BACKEND)
    original = path.read_text(encoding="utf-8")
    probe = src.parent / "Probe.fai"
    probe.write_text(PROBE, encoding="utf-8")
    samples = []
    program = src / "target/debug/fai"
    for case, text, expected in changes("rust", "diagnostics" if operation == "check" else task, original):
        if case not in {"setup", "unchanged"}:
            path.write_text(text, encoding="utf-8")
        start = time.perf_counter_ns()
        result = subprocess.run(command, cwd=src, env=env, capture_output=True, timeout=1800)
        elapsed = time.perf_counter_ns() - start
        failed = case == "error" or (operation == "test" and case == "edit")
        check(result.returncode == (101 if failed else 0),
              f"{command}: unexpected Cargo status {result.returncode}: {result.stderr[-1500:]!r}")
        rebuilt = re.findall(r"(?m)^\s*(?:Checking|Compiling) ([\w-]+) ", result.stderr.decode())
        if case not in {"setup", "unchanged"}:
            check(("fai-cli" if task == "command" else "fai-codegen") in rebuilt,
                  f"{operation} {task}: expected a Rust rebuild at {case} {len(samples)}; "
                  f"input {rebuild.digest(text)}, exit {result.returncode}, rebuilt {rebuilt}; "
                  f"stdout: {result.stdout[-600:]!r}; stderr: {result.stderr[-1500:]!r}")
        sample = {"case": case, "ns": elapsed, "status": result.returncode,
                  "input": rebuild.digest(text), "rebuilt": rebuilt}
        if case == "error":
            check(b"error[E0308]" in result.stderr, "expected a Rust type error")
        if operation == "test":
            status = "FAILED" if failed else "ok"
            check(b"running 1 test\n" in result.stdout
                  and f"test {RUST_TESTS[task][1]} ... {status}\n".encode() in result.stdout,
                  f"the intended Rust test did not run: {result.stdout[-600:]!r}")
            sample.update(test=RUST_TESTS[task][1], outcome=status)
        if operation == "build":
            action = expected if task == "command" else "build-info"
            info = json.loads(subprocess.check_output([program, action], cwd=src, env=env, timeout=30))
            check(info["schemaVersion"] == 1 and info["sourceId"] == compiler.source_id(src),
                  "stale Rust compiler build identity")
            if task == "backend":
                probe_run = subprocess.run([program, "--no-daemon", "--no-local", "--offline", "run", probe],
                                           env=env, cwd=src, capture_output=True, timeout=180)
                check(probe_run.returncode == 0 and not probe_run.stderr
                      and probe_run.stdout == f"{expected}\n".encode(), "stale Rust instruction selection")
            sample.update(answer=expected, sourceId=info["sourceId"])
        samples.append(sample)
    check(path.read_text(encoding="utf-8") == original, "Rust control did not restore the original file")
    return {"path": path.relative_to(src).as_posix(), "cargo": command, "samples": samples}


def rust_environment(jobs):
    env = dict(os.environ)
    for key in ("CARGO_TARGET_DIR", "FAI_BUILD_PROFILE", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
                "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "FAI_BOOTSTRAP_CASES", "FAI_BOOTSTRAP_REPLAY",
                "FAI_BOOTSTRAP_REPLAY_IR", "FAI_BOOTSTRAP_REPLAY_QUERIES", "FAI_BOOTSTRAP_TEST_CLIENT"):
        env.pop(key, None)
    env.update(CARGO_INCREMENTAL="1", CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0",
               CARGO_TERM_COLOR="never", CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS=str(jobs))
    return env


def compare(folder, kit, jobs):
    revision = portable.source_revision(ROOT)
    manifest = {"schemaVersion": 1, "revision": revision, "machine": measure.machine_info(),
                "jobs": jobs, "rustc": subprocess.check_output(["rustc", "-Vv"], text=True),
                "cargo": subprocess.check_output(["cargo", "--version"], text=True).strip(),
                "profiles": {"rust": "incremental dev/test, debug information disabled",
                             "fai": "relocated ci, allocation counters enabled, persistent session"},
                "probe": PROBE, "runner": compiler.file_digest(Path(__file__)), "results": {}}
    os.environ.update(FAI_WORKERS=str(jobs), RAYON_NUM_THREADS=str(jobs))
    using = rust_environment(jobs)
    with scratch(folder, revision) as source:
        tools, manifest["kit"] = kit_tools(kit, source)
        for language, tasks in (("fai", dict.fromkeys(row[0] for row in COMPARISONS)),
                                ("rust", dict.fromkeys(row[1] for row in COMPARISONS))):
            records = {}
            for name in tasks:
                print(f"Measuring {language}: {name}", flush=True)
                operation, _, task = name.partition("-")
                if language == "rust":
                    data = rust_loop(source, operation, task, using)
                else:
                    project = source / "compiler"
                    with tempfile.TemporaryDirectory(dir=folder) as tmp:
                        if name == "diagnostics":
                            data = fai_check(tools, project, Path(tmp))
                        else:
                            data = fai_session(tools, project, Path(tmp), operation, task)
                data["metrics"] = metrics(data["samples"], diagnostics=name == "diagnostics" or operation == "check")
                path = folder / f"{language}-{name}.json"
                rebuild.write(path, data)
                records[name] = {"sha256": compiler.file_digest(path), "metrics": data["metrics"]}
            manifest["results"][language] = records
        check(compiler.source_id(source) == compiler.source_id(ROOT), "a measured source was not restored")
    check(portable.source_revision(ROOT) == revision, "checkout changed while measuring")
    rebuild.write(folder / "summary.json", manifest)
    return manifest


def render(manifest):
    print("\n| Warm edits | Fai median | Rust median | Rust / Fai |")
    print("|---|---:|---:|---:|")
    for fai, rust, title in COMPARISONS:
        def median(language, name):
            return manifest["results"][language][name]["metrics"]["edit"]["medianNs"] / 1e6
        first, second = median("fai", fai), median("rust", rust)
        print(f"| {title} | {first:,.1f} ms | {second:,.1f} ms | {second / first:.2f}× |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kit", type=Path, help="relocated Linux candidate directory from native qualification")
    parser.add_argument("--jobs", type=int, default=4)
    options = parser.parse_args()
    check(options.jobs > 0, "worker count must be positive")
    check(shutil.which("cargo") and shutil.which("tar"), "Cargo and tar are required")
    output = rebuild.new_run(bootstrap.OUT, "feedback")
    print(f"Feedback observations: {output}", flush=True)
    render(compare(output, options.kit.resolve(strict=True), options.jobs))
