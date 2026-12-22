"""Run the same compiler sources through enabled and single-control native compilers."""

import contextlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import time

from bootstrap_native import check, tool_identity
import bootstrap_rebuild as rebuild
import bootstrap_sandbox as isolation
import bootstrap_scalar as scalar
import bootstrap_services as services
import compiler


MODES = ("default", "no-reuse", "no-borrow", "no-fusion", "no-spread", "no-inline")
PHASES = ("checking", "lowering", "callingConventions", "ownership", "emission", "encoding")


def timing_runtime(root, out, inputs):
    """Use the driver's runtime build recipe, omitting assertions and allocation instrumentation."""
    target = inputs.metadata["compiler"]["target"]
    directory = out / "runtime-timing"
    args = ["cargo", "rustc", "--locked", "--target", target, "--manifest-path",
            "crates/fai-runtime/Cargo.toml", "--lib", "--crate-type", "staticlib",
            "--release", "--target-dir", str(directory), "--", "--print", "native-static-libs"]
    env = {**os.environ, "CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS": "false",
           "CARGO_TERM_COLOR": "never", "CARGO_INCREMENTAL": "0"}
    result = subprocess.run(args, cwd=root, env=env, text=True, capture_output=True, timeout=1200)
    check(result.returncode == 0, f"could not build timing runtime: {result.stderr[-2000:]}")
    notes = [line.partition("native-static-libs:")[2].split() for line in result.stderr.splitlines()
             if "native-static-libs:" in line]
    check(notes and notes[-1] == inputs.metadata["nativeFlags"], "different native runtime flags")
    archive = rebuild.regular(directory / target / "release/libfai_runtime.a")
    return archive, {"sha256": compiler.file_digest(archive), "command": args, "flags": notes[-1],
                     "profile": "release", "debugAssertions": False, "allocationStats": False}


def relink(inputs, folder, record, runtime, destination):
    """Link the exact measured objects against the counter-free native runtime."""
    files = []
    for name, expected in record["output"]["linkedInputs"]:
        if name.startswith("/out/"):
            path = rebuild.safe_file(folder / "build/out", name)
            check(compiler.file_digest(path) == expected, f"timing object changed: {path}")
            files.append(path)
    check(len(files) == len(record["output"]["objects"]), "incomplete timing link")
    mapping = destination.with_suffix(".map")
    args = ["/usr/bin/cc", *files, runtime, "-o", destination, "-Wl,--gc-sections",
            f"-L{inputs.sdk / 'lib'}", *inputs.metadata["nativeFlags"], f"-Wl,-Map={mapping}"]
    subprocess.run(args, check=True, env=isolation.ENVIRONMENT, timeout=120)
    actual = list(map(isolation.virtual, isolation.loads(mapping)))
    check([p for p in actual if p in inputs.linker.hashes] == list(inputs.linker.inputs),
          "unexpected native inputs in timing link")
    check([p for p in actual if p not in inputs.linker.hashes] == list(map(str, [*files, runtime])),
          "different compiler objects in timing link")
    return compiler.file_digest(destination)


def signature_count(record, suffix):
    return sum(obj["abi"]["name"].endswith(suffix)
               for obj in record["output"]["objects"].values())


def activated(baseline, other, mode):
    check(mode != "default" and mode in MODES and other["mode"] == mode, "wrong control")
    for field in ("sources", "sdk", "adapter", "producer", "linker"):
        check(other[field] == baseline[field], f"{mode}: different {field}")
    a, b = baseline["output"], other["output"]
    check(a["signatures"] == b["signatures"] and a["locals"] == b["locals"]
          and not a["diagnostics"] and not b["diagnostics"], f"{mode}: different compiler types")
    original, control = a["objects"], b["objects"]
    changed = sorted(name for name in original.keys() & control.keys()
                     if original[name]["instructions"] != control[name]["instructions"])
    removed = sorted(original.keys() - control.keys())
    added = sorted(control.keys() - original.keys())
    check(changed and a["executable"] != b["executable"], f"{mode}: control did not change code")
    if mode == "no-spread":
        check(signature_count(baseline, "_p") > 0 and signature_count(other, "_p") == 0,
              "integer/state layout was not switched")
    if mode == "no-fusion":
        check(any(k.startswith("Machine.word$loop$") for k in removed),
              "mapped range was not materialized by the control")
    if mode in {"no-borrow", "no-reuse"}:
        check(any(original[name]["abi"] != control[name]["abi"] for name in changed),
              f"{mode}: the calling conventions did not change")
    return {"changed": changed, "removed": removed, "added": added}


def resident_build(retained, stages):
    """An object cache hit must not conceal eviction of the inference graph."""
    check(0 < retained <= 131_072, "invalid compiler profile state")
    check(all(stage.get("evictions") == 0 for stage in stages),
          "the compiler's own build evicted query results")


def profile_answer(data, expected):
    check(data["schemaVersion"] == 1 and data["ok"] and set(data["phases"]) == set(PHASES),
          "incomplete compiler profile")
    check(all(data["phases"][name]["executions"] > 0 for name in PHASES if name != "encoding"),
          "the profile skipped a query family")
    compilation = scalar.validated(data["compilation"])
    check(compilation["ok"], "invalid compiler profile state")
    resident_build(data["retained"], data["phases"].values())
    check(all(rebuild.digest(compilation[k]) == expected[k] for k in ("signatures", "locals")),
          "compiler profile changed the checked signatures or local types")
    code = data["instructions"]
    for name, obj in expected["objects"].items():
        if name != "$launcher":
            check(code.get(name) == obj["instructions"], f"profile instructions differ: {name}")
    work = {name: {k: value for k, value in phase.items() if k != "wallMs"}
            for name, phase in data["phases"].items()}
    return {"semantic": rebuild.digest(services.semantic(compilation)), "analysis": work,
            "work": rebuild.digest(compilation["work"]), "definitions": len(code),
            "instructions": rebuild.digest(code), "retained": data["retained"]}


def profile(inputs, compiler_exe, folder, expected, counters):
    files = [inputs.sources / name.removeprefix("/src/") for name in rebuild.source_args(inputs.files)]
    args = ["program", "profile", "default", inputs.sdk, *files]
    if counters:
        result = subprocess.run([compiler_exe, *args], env={**isolation.ENVIRONMENT,
                                "FAI_REPORT_ALLOCATIONS": "1", "FAI_REPORT_RSS": "1"},
                                check=True, capture_output=True, timeout=600)
        raw = result.stdout
        (folder / "allocation-stats.txt").write_bytes(result.stderr)
        usage = resource_usage(result.stderr)
        label = "accounted"
    else:
        start = time.perf_counter_ns()
        result = subprocess.run([compiler_exe, *args], env=isolation.ENVIRONMENT, check=True,
                                capture_output=True, timeout=600)
        elapsed = time.perf_counter_ns() - start
        check(not result.stderr, f"unexpected timing output: {result.stderr[:200]!r}")
        raw = result.stdout
        usage = {"executionNs": elapsed}
        label = "timed"
    (folder / f"{label}.json").write_bytes(raw)
    data = json.loads(raw)
    answer = profile_answer(data, expected)
    return {**usage, "answer": answer, "phases": data["phases"]}


def resource_usage(stderr):
    lines = stderr.splitlines()
    rss = [int(line.split(b": ")[1]) for line in lines if line.startswith(b"fai-peak-rss-kib: ")]
    check(len(lines) == 2 and len(rss) == 1 and rss[0] > 0, f"unexpected runtime output: {stderr[:180]}")
    return {"peakRssKiB": rss[0], "counters": scalar.allocation_report(stderr)}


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


def controls(root, out, inputs, binaries, baseline, folder):
    folder.mkdir()
    runtime, runtime_info = timing_runtime(root, out, inputs)
    rebuild.write(folder / "runtime.json", runtime_info)
    results = {}
    original = None
    for mode in MODES:
        print(f"Measuring the compiler with {mode}", flush=True)
        directory = folder / mode
        directory.mkdir()
        if mode == "default":
            exe = binaries["two"]
            artifacts, record, changes = inputs.sources.parent / "two", baseline, None
        else:
            artifacts = directory / "compiler"
            exe, record = inputs.build(binaries["one"], artifacts, mode, detailed=False)
            changes = activated(baseline, record, mode)
        timing = directory / "timing-compiler"
        executable = relink(inputs, artifacts, record, runtime, timing)
        timed = profile(inputs, timing, directory, baseline["output"], False)
        accounted = profile(inputs, exe, directory, baseline["output"], True)
        if original is None:
            original = timed["answer"]
        check(timed["answer"] == accounted["answer"] == original,
              f"{mode}: changing the compiler's optimization changed the program it compiled")
        row = {"compiler": record["output"]["executable"], "timingCompiler": executable,
               "changes": changes, "time": timed, "storage": accounted}
        if mode != "default":
            initial = results["default"]["storage"]["counters"]
            row["disabledMinusEnabled"] = {k: v - initial[k] for k, v in accounted["counters"].items()
                                          if isinstance(v, int)}
        rebuild.write(directory / "measurement.json", row)
        results[mode] = row
    return {"modes": results, "runtime": runtime_info, "host": machine_info()}


def workspace_tools(inputs, binary):
    _, identity = tool_identity(binary, inputs.adapter, inputs.sdk)
    return services.Tools(binary, inputs.adapter, inputs.sdk, identity, "/usr/bin/cc",
                          tuple(inputs.metadata["nativeFlags"]))


def compact(row):
    return {"semantics": rebuild.digest(services.semantic(row)),
            "diagnostics": row["diagnostics"], "ok": row["ok"]}


def replay_builds(inputs, binary, folder):
    """Edit the compiler it is building, keeping exactly one compiler process warm."""
    folder.mkdir()
    sources = folder / "source"
    shutil.copytree(inputs.sources, sources)
    files = [sources / p.removeprefix("/src/") for p in rebuild.source_args(inputs.files)]
    tools = workspace_tools(inputs, binary)
    path = sources / "codegen/ScalarMachine.fai"
    original = path.read_bytes()
    before, after = b'| "+" -> Machine.Add', b'| "+" -> Machine.Sub'
    check(original.count(before) == 1, "missing scalar instruction helper")
    changed = original.replace(before, after)
    broken = changed + b"\nlet invalid = 1 + true\n"
    # Keep the definition well typed but invalidate its own callers, including
    # the use in ScalarEmit. No native output is valid for this revision.
    signature = changed.replace(b"internal flag : Bool ->", b"internal flag : Option Bool ->")
    signature = signature.replace(b"if b then 1 else 0", b"if Option.withDefault false b then 1 else 0")
    check(signature != changed, "missing flag signature edit")
    samples = [("initial", original), ("unchanged", original), ("comment", b"// cold\n" + original),
               ("instruction", changed), ("error", broken), ("moved", "// λ\n".encode() + broken),
               ("signature", signature), ("repaired", original)]
    rows = {}
    with scalar.session(tools, folder / "warm") as process:
        for name, content in samples:
            print(f"Replaying compiler edit: {name}", flush=True)
            path.write_bytes(content)
            diagnostic, check_ns = scalar.exchange(process, "check", files, timeout=600, limit=1 << 27)
            scalar.validated(diagnostic)
            response, build_ns = scalar.exchange(process, "build", files, timeout=600, limit=1 << 27)
            scalar.validated(response)
            resident_build(response["retained"], [diagnostic["work"], response["work"]])
            start = time.perf_counter_ns()
            cold = subprocess.check_output([*tools("build", "default", folder / name), "--", *files],
                                           timeout=600)
            cold_ns = time.perf_counter_ns() - start
            fresh = scalar.validated(json.loads(cold))
            check(services.semantic(response) == services.semantic(diagnostic) ==
                  services.semantic(fresh), f"{name}: incremental compiler diagnostics differ")
            objects = scalar.evidence(response)["objects"]
            check(objects == scalar.evidence(fresh)["objects"], f"{name}: incremental objects differ")
            check(response["ok"] == (name not in {"error", "moved", "signature"}),
                  f"{name}: unexpected edit outcome: {response['diagnostics'][:2]}")
            executable = None
            if response["ok"]:
                executable = compiler.file_digest(Path(response["program"]))
                check(executable == compiler.file_digest(Path(fresh["program"])),
                      f"{name}: clean and incremental executable bytes differ")
                check(not any(item["hit"] for item in fresh["objects"]), "cold cache hit")
            rebuilt = [item["name"] for item in response["objects"] if not item["memory"]]
            misses = [item["name"] for item in response["objects"] if not item["hit"]]
            rows[name] = {**compact(response), "checkNs": check_ns, "buildAfterCheckNs": build_ns,
                          "coldBuildNs": cold_ns, "checkWork": diagnostic["work"],
                          "buildWork": response["work"], "coldWork": fresh["work"],
                          "warmTransport": scalar.transport(response), "coldTransport": scalar.transport(fresh),
                          "retained": response["retained"], "executable": executable,
                          "objects": rebuild.digest(objects), "memoryMisses": rebuilt,
                          "cacheMisses": misses, "source": compiler.file_digest(path)}
            rebuild.write(folder / f"{name}.json", rows[name])
            # Per-file evidence is kept independently of temporary products.
            rebuild.write(folder / f"{name}-objects.json", objects)
            shutil.rmtree(folder / name)
            shutil.rmtree((folder / name).with_suffix(".cache"), ignore_errors=True)
    check(rows["unchanged"]["checkWork"]["executions"] == 0 and
          rows["unchanged"]["buildWork"]["executions"] == 0, "an unchanged compiler rebuilt queries")
    check(rows["comment"]["checkWork"]["inference"] == 0 and not rows["comment"]["memoryMisses"],
          "a comment changed compiler objects")
    check(rows["instruction"]["cacheMisses"] == ["ScalarMachine.binary"] and
          rows["instruction"]["checkWork"]["events"] == [{"infer": ["ScalarMachine.instruction"]}],
          "private edit must recheck the selector and emit just its inlining caller")
    check(rows["error"]["diagnostics"] and rows["moved"]["checkWork"]["inference"] == 0 and
          [n + len("// λ\n".encode()) for n in rows["error"]["diagnostics"][0]["span"]]
          == rows["moved"]["diagnostics"][0]["span"],
          "moving the error did not update its location")
    callers = {Path(error["path"]).stem for error in rows["signature"]["diagnostics"]}
    check({"ScalarMachine", "ScalarEmit"} <= callers and rows["signature"]["checkWork"]["inference"] > 1,
          "signature change did not reach the module's callers")
    check(rows["repaired"]["objects"] == rows["initial"]["objects"] and
          rows["repaired"]["executable"] == rows["initial"]["executable"] and
          not rows["repaired"]["cacheMisses"], "repair did not recover the original artifacts")
    return rows


def replay_tests(root, inputs, binary, folder):
    folder.mkdir()
    sources = folder / "source"
    shutil.copytree(inputs.sources, sources)
    test = sources / "CompilerCommandTests.fai"
    shutil.copyfile(root / "compiler/tests" / test.name, test)
    files = [test, *sorted(p for p in sources.rglob("*.fai") if p != test)]
    tools = workspace_tools(inputs, binary)
    path = sources / "CompilerCommand.fai"
    original = path.read_text()
    old = '["identify"] -> Ok Identify'
    check(original.count(old) == 1, "missing command recognizer")
    bad = original.replace(old, '["identify"] -> Err "disabled"')
    options = ["--filter", "identify the compiler", "--timeout-ms", "120000"]
    rows = {}
    with scalar.session(tools, folder / "session") as process:
        for name, text in [("initial", original), ("warm", original), ("changed", bad),
                           ("repair", original)]:
            path.write_text(text)
            warm, elapsed = scalar.exchange(process, "test", [*options, *files], timeout=600, limit=1 << 27)
            services.worker(warm)
            start = time.perf_counter_ns()
            raw = subprocess.check_output([binary, "program", "test", "default", inputs.adapter,
                                           folder / name, inputs.sdk, *options, *files], timeout=600)
            cold_ns = time.perf_counter_ns() - start
            fresh = services.worker(json.loads(raw))
            check(services.semantic(warm["compilation"]) == services.semantic(fresh["compilation"])
                  and warm["results"] == fresh["results"] and len(warm["results"]) == 1,
                  f"{name}: test result differs from the clean compiler")
            case = warm["results"][0]
            check(case["name"] == "identify the compiler" and warm["ok"] == (name != "changed")
                  and case["code"] == ("FAI6009" if name == "changed" else ""),
                  f"{name}: unexpected compiler test outcome: {case}")
            rows[name] = {"testNs": elapsed, "coldTestNs": cold_ns, "result": case,
                          "work": warm["compilation"]["work"], "coldWork": fresh["compilation"]["work"]}
    check(rows["warm"]["work"]["executions"] == 0 and rows["changed"]["work"]["inference"] == 1,
          "an unchanged test or its private edit invalidated unrelated definitions")
    return rows


@contextlib.contextmanager
def counted_session(tools, path):
    env = {**isolation.ENVIRONMENT, "FAI_REPORT_ALLOCATIONS": "1", "FAI_REPORT_RSS": "1"}
    with subprocess.Popen(tools("session", "default", path), env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.kill()


def storage(inputs, binary, folder, edits, unrelated):
    """Collect natural high-water storage for a fixed-size set of compiler inputs."""
    folder.mkdir()
    tools = workspace_tools(inputs, binary)
    sources = folder / "source"
    shutil.copytree(inputs.sources, sources)
    for i in range(unrelated):
        (sources / f"Other{i}.fai").write_text(f"module Other{i}\nlet value x = x + {i}\n")
    files = sorted(sources.rglob("*.fai"))
    path = sources / "codegen/ScalarMachine.fai"
    original = path.read_bytes()
    changed = original.replace(b'| "+" -> Machine.Add', b'| "+" -> Machine.Sub')
    check(changed != original, "no source change for storage workload")
    retained, work, answers, resident = [], {}, {}, []
    with counted_session(tools, folder / "active") as process:
        for rev in range(edits + 1):
            path.write_bytes(changed if rev % 2 else original)
            row, _ = scalar.exchange(process, "check", files, timeout=600, limit=1 << 27)
            check(scalar.validated(row)["ok"], f"unexpected storage workload failure at {rev}")
            retained.append(row["retained"])
            state = "removeReference" if rev % 2 else "restoreReference"
            answer = rebuild.digest(services.semantic(row))
            check(answers.setdefault(state, answer) == answer, f"unstable answers at edit {rev}")
            if rev:
                # Replacing Add with a second occurrence of Sub removes one
                # lookup. Reversing the edit adds that dependency back.
                counts = {key: row["work"][key] for key in ("inference", "executions", "edges")}
                check(work.setdefault(state, counts) == counts, f"unstable work at edit {rev}")
                check(row["work"]["events"] == [{"infer": ["ScalarMachine.instruction"]}],
                      "the compiler re-inferred unrelated definitions")
            stat = Path(f"/proc/{process.pid}/status").read_text()
            resident.append(int(next(line for line in stat.splitlines()
                                     if line.startswith("VmRSS:")).split()[1]))
        process.stdin.close()
        check(process.wait(timeout=120) == 0 and not process.stdout.read(), "session failed at exit")
        stderr = process.stderr.read()
    check(max(retained) == min(retained) and max(retained) <= 65536, "growing memo count")
    check(len(work) == 2 and work["restoreReference"]["edges"] ==
          work["removeReference"]["edges"] + 1, "the edit failed to change the query dependencies")
    usage = resource_usage(stderr)
    return {"edits": edits, "unrelated": unrelated, "residentKiB": resident,
            "retained": retained[0], "work": work, "answers": answers,
            "storage": usage["counters"], "peakRssKiB": usage["peakRssKiB"]}


def space(inputs, binary, folder):
    folder.mkdir()
    short = storage(inputs, binary, folder / "short", 8, 5)
    long = storage(inputs, binary, folder / "long", 64, 5)
    large = storage(inputs, binary, folder / "large", 8, 50)
    check(short["work"] == large["work"] == long["work"], "local work grew with unrelated modules")
    for key in ("peakLiveObjects", "peakLiveBytes", "peakBackingBytes", "retainedSlabBytes"):
        check(long["storage"][key] <= short["storage"][key] * 1.1,
              f"{key} grew across fixed-size repeated edits")
    return {"short": short, "long": long, "large": large}
