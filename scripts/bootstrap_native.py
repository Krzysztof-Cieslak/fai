"""Shared tool identities, subprocess checks and incremental query measurements."""

import hashlib
import json
import os
import subprocess
import sys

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
