"""Exercise a Fai-written compiler directly from source, including warm edits."""

import contextlib
import json
import os
from pathlib import Path
import select
import subprocess
import tempfile
import time

import bootstrap_native
import compiler
from bootstrap_native import check, run_json


def validated(row):
    check(row.get("schemaVersion") == 1 and "error" not in row
          and isinstance(row.get("ok"), bool), f"compiler request failed: {row}")
    check(row["ok"] == (row["diagnostics"] == []), "inconsistent compiler diagnostics")
    check(row["ok"] or (not row["objects"] and row["program"] is None),
          "unsuccessful compilation published an artifact")
    names = [obj["name"] for obj in row["objects"]]
    check(len(set(names)) == len(names), "duplicate object name")
    for obj in row["objects"]:
        path = Path(obj["object"])
        check(path.is_file() and path.read_bytes().startswith(b"\x7fELF"), "missing ELF object")
        if obj["hit"]:
            check(not obj["adapter"], "cache hit ran the adapter")
        else:
            reply = json.loads(obj["adapter"])
            check(reply["ok"] and reply["version"] == 1 and not obj["memory"]
                  and reply["objectBytes"] == path.stat().st_size, "invalid adapter response")
    return row


def evidence(row):
    return {"ok": row["ok"], "signatures": row["signatures"], "diagnostics": row["diagnostics"],
            "locals": row.get("locals"),
            "objects": {o["name"]: {"key": o["key"], "sha256": compiler.file_digest(Path(o["object"]))}
                        for o in row["objects"]}}


def transport(row):
    metrics = ("readNs", "validateNs", "compileNs", "writeNs", "inputBytes", "objectBytes")
    replies = [json.loads(obj["adapter"]) for obj in row["objects"] if not obj["hit"]]
    return {"wallMs": row["wallMs"], "emitted": len(replies),
            "adapter": {key: sum(r[key] for r in replies) for key in metrics}}


def same_revision(incremental, fresh):
    left, right = evidence(incremental), evidence(fresh)
    check(left == right, f"incremental and clean results diverged: {left} != {right}")
    return left


def exchange(process, command, paths, *, timeout=120, limit=16777216):
    started = time.perf_counter_ns()
    line = "\t".join([command, *map(str, paths)]) + "\n"
    process.stdin.write(line.encode())
    process.stdin.flush()
    response = bytearray()
    end = time.monotonic() + timeout
    while not response.endswith(b"\n"):
        ready, _, _ = select.select([process.stdout], [], [], max(0, end - time.monotonic()))
        check(ready, f"{command} timed out")
        part = os.read(process.stdout.fileno(), 65536)
        check(part and len(response) + len(part) <= limit, "incomplete or oversized compiler response")
        response.extend(part)
    elapsed = time.perf_counter_ns() - started
    return json.loads(response), elapsed


def request(process, command, paths):
    response, elapsed = exchange(process, command, paths)
    return validated(response), elapsed


@contextlib.contextmanager
def session(tools, root):
    args = tools("session", "default", root)
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        try:
            yield process
            process.stdin.close()
            check(process.wait(timeout=15) == 0, "compiler session failed")
            check(not process.stdout.read(), "unexpected extra response")
        finally:
            if process.poll() is None:
                process.kill()


def changes(root, tools, size):
    root.mkdir()
    paths = [root / f"{s}.fai" for s in ["Helper", "Probe", *(f"F{i}" for i in range(size))]]
    paths[1].write_text("module Probe\npublic probe : Int -> Int\nlet probe x = Helper.helper x\n")
    for i, path in enumerate(paths[2:]):
        path.write_text(f"module {path.stem}\npublic g{i} : Int -> Int\nlet g{i} x = x + {i}\n")
    scenarios = [
        ("cold", "x + 1", (size + 2,) * 3, size + 2),
        ("warm", "x + 1", (0, 0, 0), 0),
        ("body", "x + 2", (1, 1, 1), 1),
        ("comment", "x + 2", (0, 0, 0), 0),
        ("loan", "0", (1, 2, 2), 2),
        ("revert", "x + 1", (1, 2, 2), 0),
        ("error", "x + true", None, 0),
        ("repair", "x + 1", None, 0),
    ]
    revisions = {}
    with session(tools, root / "warm") as live:
        for index, (name, expr, counts, misses) in enumerate(scenarios):
            comment = "// moved λ\n" if name == "comment" else ""
            source = f"module Helper\n{comment}public helper : Int -> Int\nlet helper x = {expr}\n"
            paths[0].write_text(source, encoding="utf-8")
            row, elapsed = request(live, "objects", paths)
            with session(tools, root / f"clean-{index}") as cold:
                fresh, _ = request(cold, "objects", paths)
            check(not any(o["hit"] for o in fresh["objects"]), "clean build reused prior artifacts")
            actual = same_revision(row, fresh)
            work = row["work"]
            if counts is not None:
                check(row["ok"] and len(row["objects"]) == size + 2,
                      f"{name}: expected {size + 2} definitions")
                check(tuple(work[k] for k in ("inference", "borrow", "objects")) == counts,
                      f"{name}: wrong incremental work: {work}")
            check(sum(not o["hit"] for o in row["objects"]) == misses,
                  f"{name}: wrong number of emitted objects")
            if name == "warm":
                check(work["executions"] == work["edges"] == 0, "unchanged build did query work")
                checked, _ = request(live, "check", paths)
                check(checked["ok"] and checked["work"]["executions"] == 0
                      and checked["signatures"] == row["signatures"], "check missed warm inference")
            if name == "error":
                check([issue["code"] for issue in row["diagnostics"]] == ["FAI3001"],
                      "missing type error")
            if name in {"repair", "revert"}:
                check(actual == revisions["cold"]["observations"], f"{name} changed the program")
            revisions[name] = {"source": source, "work": work, "observations": actual,
                               "transport": transport(row), "roundTripNs": elapsed}
    return revisions


def compare_work(small, large):
    for name in ("warm", "body", "comment", "loan", "revert"):
        for key in ("executions", "edges", "inference", "borrow", "objects", "events"):
            check(small[name]["work"][key] == large[name]["work"][key],
                  f"{name}: {key} grew with unrelated modules")


def allocation_report(stderr):
    prefix = b"fai-allocation-stats: "
    rows = [json.loads(line[len(prefix):]) for line in stderr.splitlines()
            if line.startswith(prefix)]
    check(len(rows) == 1, "expected one allocation window")
    stats = rows[0]
    check(stats["domain"] == "fai-object-storage-v1"
          and stats["baselineLiveObjects"] == stats["finalLiveObjects"] == 0
          and stats["baselineLiveBytes"] == stats["finalLiveBytes"] == 0,
          f"unbalanced native owners: {stats}")
    return stats


def project(directory, sources):
    (directory / "src").mkdir(parents=True)
    entry = next(iter(sources))
    (directory / "fai.toml").write_text(
        'manifest-version = 1\n[package]\nname = "scalar-demo"\nversion = "0.1.0"\n'
        'auto-main = false\npublish = false\n[[bin]]\nname = "demo"\n'
        f'path = "src/{entry}.fai"\n')
    files = []
    for module, source in sources.items():
        path = directory / f"src/{module}.fai"
        path.write_text(source, encoding="utf-8")
        files.append(path)
    return files


def rust_signature(reference, name):
    return run_json([*reference, "query", "type", name])["type"]["display"]


def program(directory, tools, binary, sources, expected, modes):
    files = project(directory, sources)
    reference = [binary, "--no-daemon", "--no-local", "--offline", "-C", directory]
    rust = subprocess.check_output([*reference, "run", "--bin", "demo"], timeout=90)
    check(rust == expected, f"unexpected reference output: {rust!r}")
    runtime = rust_signature(reference, "Prelude.defaultRuntime")
    answers = {}
    for mode in modes:
        prefix = tools("build", mode, directory / mode)
        started = time.perf_counter_ns()
        row = validated(run_json([*prefix, "--", *files]))
        built = time.perf_counter_ns() - started
        check(row["ok"] and row["program"], f"failed to build program: {row}")
        if mode == "default":
            for name, actual in row["signatures"].items():
                signature = rust_signature(reference, name).replace(runtime, "Runtime").replace("()", "Unit")
                check(signature == actual, f"{name}: expected {signature}, got {actual}")
        started = time.perf_counter_ns()
        run = subprocess.run([row["program"]], capture_output=True, timeout=20, check=True,
                             env={**os.environ, "FAI_REPORT_ALLOCATIONS": "1"})
        elapsed = time.perf_counter_ns() - started
        check(run.stdout == rust, f"{mode} disagrees with reference: {run.stdout!r}")
        stats = allocation_report(run.stderr)
        batches = {o["name"]: json.loads(Path(o["object"]).with_name("batch.json").read_text())
                   for o in row["objects"]}
        answers[mode] = {"counters": stats, "buildNs": built, "executionNs": elapsed,
                         "transport": transport(row),
                         "batches": batches, "output": run.stdout.decode(),
                         "observations": evidence(row)}
    return answers


def trap(directory, tools, operation):
    source = ("module Trap\ndiscard : Int -> Int\nlet discard x = 1\n"
              "public main : Runtime -> Unit / { Console }\nlet main rt =\n"
              "  let _ = rt.console.writeLine \"before\"\n"
              f"  let _ = discard (7 {operation} 0)\n"
              "  rt.console.writeLine \"after\"\n")
    files = project(directory, {"Trap": source})
    row = validated(run_json([*tools("build", "default", directory / "build"), "--", *files]))
    check(row["ok"], "failed to compile a runtime fault")
    result = subprocess.run([row["program"]], cwd=directory, capture_output=True, timeout=15)
    reason = b"division" if operation == "/" else b"remainder"
    check(result.returncode != 0 and result.stdout == b"before\n"
          and b"integer " + reason + b" by zero" in result.stderr,
          f"strict operand did not fault in order: {result}")
    return {"source": source, "status": result.returncode, "stderr": result.stderr.decode()}


def loop_check(observation, enabled):
    batch = observation["batches"]["AllocationFree.loop"]
    [function] = batch["functions"]
    check(function["signature"]["params"] == ["i64", "i64"]
          and function["signature"]["returns"] == ["i64"], "scalar representation changed")
    ops = [op for block in function["blocks"] for op in block["ops"]]
    calls = [op["call"][0] for op in ops if "call" in op]
    check(calls == ([] if enabled else [function["signature"]["name"]]),
          "expected a register loop with one recursive call in the control")
    check(any(op.get("bin", [""])[0] == "mul" for op in ops), "missing raw arithmetic")
    check(observation["counters"]["allocations"] == 0, "scalar loop allocated")


def diagnostics(directory, binary, candidate):
    directory.mkdir()
    path = directory / "Negative.fai"
    results = []
    for body in ["let bad = missing 1", "let f x = x + true", "let f = if 1 then 1 else 2",
                 "let f x = if x then true else 1", "let f = Prim.hash 1",
                 "let f x = Absent.name x", "public f : Int -> Bool\nlet f x = x + 1",
                 "public f : Runtime -> Unit / { Console }\nlet f rt = ()",
                 "let f = 18446744073709551616"]:
        source = f"module Negative\n// λ\n{body}\n"
        path.write_text(source, encoding="utf-8")
        ref = subprocess.run([binary, "--no-daemon", "--message-format=json", "check",
                              "--no-examples", path], capture_output=True, timeout=30)
        check(ref.returncode == 1, f"negative fixture did not produce a diagnostic: {body}")
        rust = json.loads(ref.stdout)
        expected = [(d["code"], [d["primary"]["byteStart"], d["primary"]["byteEnd"]])
                    for d in rust["diagnostics"] if d["severity"] == "error"]
        row = validated(run_json([candidate, "scalar", "check", path]))
        actual = [(d["code"], d["span"]) for d in row["diagnostics"]]
        check(expected and expected == actual,
              f"{body}: diagnostic mismatch {expected} != {actual}")
        results.append({"source": source, "diagnostics": actual})
    return results


def run(root, out, candidate, adapter, sdk, metadata, linker, binary):
    identity, digest = bootstrap_native.tool_identity(candidate, adapter, sdk)

    def tools(action, mode, directory):
        return [candidate, "scalar", action, mode, adapter, digest, directory.with_suffix(".cache"),
                directory, linker["path"], sdk, *metadata["nativeFlags"]]

    def fixture(name):
        return (root / f"bootstrap/fixtures/scalar/{name}.fai").read_text(encoding="utf-8")

    with tempfile.TemporaryDirectory(dir=out) as temp:
        base = Path(temp)
        sources = {k: fixture(k) for k in ("ConsoleProgram", "Arithmetic")}
        answer = "λ😀\0\n\n1000082\n-37\n41\n-9223372036854775808\n0\n-4\n1\n987\n57\n7\n14\n2\n12\ndone\n"
        console = program(base / "console", tools, binary, sources, answer.encode(),
                          ["default", "no-fold", "no-borrow"])
        check(console["default"]["batches"]["ConsoleProgram.discard"]["functions"][0]
              ["signature"]["params"] == []
              and console["no-borrow"]["batches"]["ConsoleProgram.discard"]["functions"][0]
              ["signature"]["params"] == ["i64"], "borrow control did not change the ABI")
        check(console["default"]["batches"]["ConsoleProgram.main"]
              != console["no-fold"]["batches"]["ConsoleProgram.main"],
              "folding control did not change emitted code")
        traps = [trap(base / "division", tools, "/"), trap(base / "remainder", tools, "%")]
        loop = {"AllocationFree": fixture("AllocationFree")}
        deep = program(base / "deep", tools, binary, loop, b"", ["default"])
        loop_check(deep["default"], True)
        short = {"AllocationFree": loop["AllocationFree"].replace("2000000", "40")}
        control = program(base / "short", tools, binary, short, b"", ["default", "no-loops"])
        loop_check(control["default"], True)
        loop_check(control["no-loops"], False)
        bad = diagnostics(base / "negative", binary, candidate)
        small = changes(base / "small", tools, 5)
        large = changes(base / "large", tools, 50)
        compare_work(small, large)
    return {"schemaVersion": 1, "tools": identity, "identity": digest, "linker": linker,
            "reference": run_json([binary, "build-info"]), "sources": {**sources, **loop},
            "console": console, "loop": deep, "control": control, "negative": bad, "traps": traps,
            "edits": {"5": small, "50": large}}
