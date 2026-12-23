"""Compare independent AOT lowering of typed functions with identical native callers."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

import compiler


def check(condition, message):
    if not condition:
        raise ValueError(message)


def run_json(args, *, timeout=150, **options):
    return json.loads(subprocess.check_output(args, timeout=timeout, **options))


def tool_identity(candidate, adapter, sdk):
    tools = {
        "compiler": compiler.file_digest(candidate),
        "adapter": compiler.file_digest(adapter),
        "sdk": sdk.name,
    }
    identity = hashlib.sha256(json.dumps(tools, sort_keys=True).encode()).hexdigest()
    return tools, identity


def build_object(candidate, adapter, identity, core, work, cache, mode, oracle):
    started = time.perf_counter_ns()
    result = run_json([candidate, "list-kernel", core, mode, adapter, identity, work, cache])
    elapsed = time.perf_counter_ns() - started
    check("error" not in result and result["schemaVersion"] == 1, f"kernel failed: {result}")
    path = Path(result["object"])
    check(path == work / "result.o" and path.is_file(), "missing object")
    check(re.fullmatch("[a-f0-9]{64}", result["key"]), "invalid object cache key")
    subprocess.run([oracle, "verify-rc"], input=json.dumps(result["owned"]).encode(),
                   check=True, timeout=30)
    row = {"mode": mode, "hit": result["hit"], "key": result["key"],
           "sha256": compiler.file_digest(path), "processNs": elapsed}
    if result["hit"]:
        check(not result["adapter"] and not (work / "batch.json").exists(),
              "cache hit ran the adapter")
    else:
        reply = json.loads(result["adapter"])
        check(reply["version"] == 1 and reply["ok"] and reply["symbols"] == ["inc"]
              and reply["objectBytes"] == path.stat().st_size, "invalid adapter response")
        row["adapter"] = reply
    return path, row


def link(cc, sdk, metadata, source, obj, output):
    subprocess.run([cc, "-std=c11", "-Wall", "-Wextra", "-Werror", "-O2", source, obj,
                    sdk / "lib/libfai_runtime.a", "-o", output, "-Wl,--gc-sections",
                    f"-L{sdk / 'lib'}", *metadata["nativeFlags"]], check=True, timeout=90)


def measure(program, size, sharing, operation):
    result = subprocess.run([program, str(size), sharing, operation], capture_output=True,
                            check=True, timeout=30, text=True,
                            env={**os.environ, "FAI_REPORT_ALLOCATIONS": "1"})
    prefix = "fai-allocation-stats: "
    reports = [json.loads(line[len(prefix):]) for line in result.stderr.splitlines()
               if line.startswith(prefix)]
    check(len(reports) == 1, "missing or repeated allocation report")
    counters = reports[0]
    check(counters["domain"] == "fai-object-storage-v1"
          and counters["baselineLiveObjects"] == counters["finalLiveObjects"] == 0
          and counters["baselineLiveBytes"] == counters["finalLiveBytes"] == 0,
          f"unbalanced native owners: {counters}")
    values = [-(1 << 63), (1 << 63) - 1] if size == "wide" else range(1, size + 1)
    expected = sum(x * x if operation == "square" else x + 1 for x in values)
    if sharing == "shared":
        expected += sum(values)
    answer = int(result.stdout)
    check(answer == expected % (1 << 64), f"unexpected answer: {answer}")
    return {"size": size, "sharing": sharing, "answer": answer, "counters": counters}


def experiment(root, candidate, adapter, sdk, metadata, cc, oracle, identity, directory, operation):
    source = (root / "bootstrap/fixtures/Increment.fai").read_bytes()
    if operation == "square":
        source = source.replace(b"x + 1", b"x * x")
    stage = directory / operation
    stage.mkdir()
    fixture = stage / "Increment.fai"
    fixture.write_bytes(source)
    reference = stage / "reference.o"
    exported = run_json([oracle, "kernel", fixture, "inc", reference])
    check(exported["schemaVersion"] == 1 and
          exported["compiler"]["sourceId"] == metadata["compiler"]["sourceId"],
          "runtime and reference sources differ")
    core = stage / "function.core"
    core.write_text(exported["input"], encoding="utf-8")
    cache = stage / "cache"

    def build(name, mode, tool_id=identity):
        return build_object(candidate, adapter, tool_id, core, stage / name, cache, mode, oracle)

    reused, cold = build("cold", "reuse")
    _, warm = build("warm", "reuse")
    fresh, disabled = build("fresh", "fresh")
    check(not cold["hit"] and warm["hit"] and not disabled["hit"]
          and cold["sha256"] == warm["sha256"] and cold["key"] != disabled["key"],
          "unexpected cold, warm or control cache behavior")
    (cache / cold["key"]).write_bytes(b"corrupt")
    _, repaired = build("repaired", "reuse")
    check(not repaired["hit"] and repaired["sha256"] == cold["sha256"],
          "corrupt entry was reused or rebuilt differently")
    _, distinct = build("distinct", "reuse", identity + "-changed")
    check(not distinct["hit"] and distinct["key"] != cold["key"], "stale tool cache hit")
    measurements = {}
    link_times = {}
    for name, obj in [("reference", reference), ("reuse", reused), ("fresh", fresh)]:
        path = stage / f"{name}-probe"
        started = time.perf_counter_ns()
        link(cc, sdk, metadata, root / "bootstrap/list_probe.c", obj, path)
        link_times[name] = time.perf_counter_ns() - started
        rows = []
        for size in [0, 1, 50, 100000, "wide"]:
            for sharing in ("unique", "shared"):
                row = measure(path, size, sharing, operation)
                if size != "wide":
                    expected = size if name != "fresh" and sharing == "unique" else size * 2
                    check(row["counters"]["allocations"] == expected,
                          f"{name}: unexpected allocation behavior for {row}")
                rows.append(row)
        measurements[name] = rows
    return {"operation": operation, "source": compiler.file_digest(fixture),
            "input": exported["coreText"], "reference": exported["ownedText"],
            "builds": [cold, warm, disabled, repaired, distinct], "linkNs": link_times,
            "measurements": measurements}


def run(root, out, candidate, adapter, sdk, metadata, cc, oracle):
    layout = json.loads((sdk / "runtime-abi.json").read_bytes())
    check(layout["wordBytes"] == 8 and layout["compact"]["fields"] == 8
          and layout["unit"] == 1, "unsupported compact field layout")
    tools, identity = tool_identity(candidate, adapter, sdk)
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        scenarios = [experiment(root, candidate, adapter, sdk, metadata, cc, oracle,
                                identity, Path(tmp), op) for op in ("increment", "square")]
    return {"schemaVersion": 1, "tools": tools, "identity": identity,
            "domain": "fai-object-storage-v1", "experiments": scenarios}


def query_work(program, count, fillers, *, scalar=False, environment=None):
    mode = ["scalar"] if scalar else []
    env = os.environ if environment is None else environment
    run = subprocess.run([program, *mode, str(count), str(fillers)], capture_output=True,
                         env={**env, "FAI_REPORT_ALLOCATIONS": "1", "FAI_REPORT_RSS": "1"},
                         timeout=60, check=True, text=True)
    work = json.loads(run.stdout)
    stats = [json.loads(line.removeprefix("fai-allocation-stats: "))
             for line in run.stderr.splitlines() if line.startswith("fai-allocation-stats: ")]
    rss = [int(line.removeprefix("fai-peak-rss-kib: "))
           for line in run.stderr.splitlines() if line.startswith("fai-peak-rss-kib: ")]
    # The runtime uses Linux's VmHWM for process residency. All hosts must
    # report exactly one allocation window owned by the benchmark.
    check(len(stats) == 1 and len(rss) == int(sys.platform == "linux")
          and len(run.stderr.splitlines()) == 1 + len(rss) and all(n > 0 for n in rss),
          f"unexpected query-work observations: {run.stderr}")
    counters = stats[0]
    check(counters["domain"] == "fai-object-storage-v1" and counters["arrayCopies"] == 0
          and counters["finalLiveObjects"] == counters["baselineLiveObjects"]
          and counters["finalLiveBytes"] == counters["baselineLiveBytes"],
          f"query workload copied an array or retained owners: {counters}")
    # Three queries read the bytes directly. A change in comment width moves
    # the syntax ranges and rechecks the item summary once per digit boundary.
    expected = ({"runs": 18 * count, "edges": 28 * count} if scalar else
                {"runs": 3 * count + len(str(count)), "edges": 5 * count})
    check(work == expected,
          f"unexpected query work after {count} edits with {fillers} fillers: {work}")
    return {"edits": count, "unrelated": fillers, "work": work, "counters": counters,
            "processPeakRssKiB": rss[0] if rss else None}


def query_series(program, scalar):
    samples = []
    for size in (5, 50):
        small, large = (query_work(program, n, size, scalar=scalar) for n in (64, 10000))
        a, b = small["counters"], large["counters"]
        check(b["peakLiveObjects"] <= a["peakLiveObjects"] + 16
              and b["peakLiveBytes"] <= a["peakLiveBytes"] + 1024
              and b["peakBackingBytes"] <= a["peakBackingBytes"] + 2 * 65536,
              f"space grew with the edit count: {a} → {b}")
        samples.extend([small, large])
    return samples


def queries(root, out, binary):
    program = out / "stage1/query-work"
    program.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run([binary, "--frozen", "--no-local", "--no-daemon", "-C", root / "compiler",
                    "build", "--bin", "query-work", "--out", program], check=True)
    return {"schemaVersion": 1, "compiler": run_json([binary, "build-info"]),
            "executable": compiler.file_digest(program), "samples": query_series(program, False),
            "scalar": query_series(program, True)}
