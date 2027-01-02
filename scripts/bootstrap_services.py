"""Validate compiler sessions, test worker responses and native control programs."""

import contextlib
from dataclasses import dataclass
import json
import os
from pathlib import Path
import select
import subprocess
import time

from bootstrap_native import check, run_json
import compiler


@dataclass(frozen=True)
class Tools:
    candidate: Path
    adapter: Path
    sdk: Path
    identity: str
    linker: str
    flags: tuple

    def __call__(self, action, mode, directory):
        return [self.candidate, "program", action, mode, self.adapter, self.identity,
                directory.with_suffix(".cache"), directory, self.linker, self.sdk, *self.flags]

    def run(self, directory, source):
        return worker(run_json([self.candidate, "program", "run", "default", self.adapter,
                                directory, self.sdk, source]))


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


def transport(row):
    metrics = ("readNs", "validateNs", "compileNs", "writeNs", "inputBytes", "objectBytes")
    replies = [json.loads(obj["adapter"]) for obj in row["objects"] if not obj["hit"]]
    return {"wallMs": row["wallMs"], "emitted": len(replies),
            "adapter": {key: sum(r[key] for r in replies) for key in metrics}}


def worker(row):
    check(row.get("schemaVersion") == 1 and isinstance(row.get("ok"), bool),
          f"invalid worker envelope: {row.get('error')}")
    compiled = validated(row["compilation"])
    check(not row["ok"] or compiled["ok"], "successful worker used an invalid program")
    if "results" in row:
        results = row["results"]
        for item in results:
            check(item["status"] in {"passed", "failed", "skipped", "listed"}
                  and bool(item["code"]) == (item["status"] == "failed"),
                  f"invalid case status: {item}")
        check(row["ok"] == (compiled["ok"] and all(x["status"] != "failed" for x in results)),
              "inconsistent case summary")
        check(compiled["ok"] or not results, "executed tests after a compile error")
    else:
        check(row["ok"] == ("stdout" in row and "stderr" in row) == ("error" not in row),
              "inconsistent execution status")
    return row


def semantic(row):
    return {k: row[k] for k in ("ok", "diagnostics", "signatures", "locals")}


def compiler_files(root):
    source = root / "compiler/src"
    main = source / "Main.fai"
    files = [main, *sorted(set(source.rglob("*.fai")) - {main})]
    check(len(files) > 50 and all(p.is_file() and not p.is_symlink() for p in files),
          "missing compiler source files")
    return files


def allocation_window(stderr):
    """Read one native measurement, which can start and end with live owners."""
    prefix = b"fai-allocation-stats: "
    rows = [json.loads(line[len(prefix):]) for line in stderr.splitlines()
            if line.startswith(prefix)]
    check(len(rows) == 1, "expected one allocation window")
    stats = rows[0]
    check(stats["domain"] == "fai-object-storage-v1", f"unexpected allocation domain: {stats}")
    return stats


def allocation_report(stderr):
    stats = allocation_window(stderr)
    check(stats["baselineLiveObjects"] == stats["finalLiveObjects"] == 0
          and stats["baselineLiveBytes"] == stats["finalLiveBytes"] == 0,
          f"unbalanced native owners: {stats}")
    return stats


def shapes(row, *, ownership=False):
    """Retain the native interfaces and dependencies of each isolated miss."""
    result = {}
    for obj in row["objects"]:
        batch_file = Path(obj["object"]).with_name("batch.json")
        batch = json.loads(batch_file.read_bytes())
        entry = batch["functions"][0]
        result[obj["name"]] = {
            "hash": compiler.file_digest(batch_file),
            "entry": entry["signature"],
            "selfCalls": sum(op["call"][0] == entry["signature"]["name"]
                             for block in entry["blocks"] for op in block["ops"] if "call" in op),
            "imports": [entry["name"] for entry in batch["imports"]],
            "blocks": sum(len(fn["blocks"]) for fn in batch["functions"]),
        }
        if ownership:
            # Only the entry executes the typed body. A first-class adapter
            # can also need a reference when converting a uniform argument.
            calls = [op["call"][0] for block in entry["blocks"] for op in block["ops"] if "call" in op]
            result[obj["name"]]["dupCalls"] = calls.count("fai_dup")
            result[obj["name"]]["dropCalls"] = calls.count("fai_drop")
    return result


def execute(program):
    env = {**os.environ, "FAI_REPORT_ALLOCATIONS": "1", "FAI_REPORT_RSS": "1"}
    start = time.perf_counter_ns()
    result = subprocess.run([program], env=env, check=True, capture_output=True, timeout=60)
    elapsed = time.perf_counter_ns() - start
    rss = [int(line.split(b": ")[1]) for line in result.stderr.splitlines()
           if line.startswith(b"fai-peak-rss-kib: ")]
    check(len(rss) == 1 and rss[0] > 0, "missing process peak RSS")
    return result.stdout, {"counters": allocation_report(result.stderr),
                           "peakRssKiB": rss[0], "executionNs": elapsed}


def build(tools, directory, files, mode="default", *, timeout=150):
    command = tools("build", mode, directory)
    row = validated(run_json([*command, "--", *files], timeout=timeout))
    check(row["ok"] and row["program"] and not any(o["hit"] for o in row["objects"]),
          f"{directory.name}: expected isolated build, got {row['diagnostics'][:4]}")
    return row
