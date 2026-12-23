"""Exercise driver cache boundaries on the original Rust fixtures in fresh Fai processes."""

from dataclasses import replace
import hashlib
import json
from pathlib import Path
import re
import tempfile
import textwrap

import bootstrap_cache as cold
from bootstrap_native import check
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import bootstrap_scalar as scalar


MARKER = b"incompatible-profile-object"
LEAF = "{ a = 0, b = 0 }"
BRANCHES = {"literal": LEAF, "edited": "{ a = 1, b = 1 }", "external": "zero",
            "variable": "{ a = x, b = x }", "restored": LEAF}
MAIN = """module Main
work : Int -> Helper.R -> Int
let work n input =
  if n <= 0 then input.a else work (n - 1) (Probe.probe input false)
public main : Runtime -> Unit / { Console }
let main r = r.console.writeLine (Int.toString (work 64 { a = 3, b = 0 }))
"""
SHARED = """module Main
read : Int -> Int
let read n =
  let before = { a = n, b = n + 100 }
  let after = Probe.probe before false
  before.b + after.b
public main : Runtime -> Unit / { Console }
let main r = r.console.writeLine (Int.toString (read 3))
"""
PIPELINES = {"list": ("List", "x + 1", 1024), "array": ("Array", "x + 1", 1),
             "partial": ("List", "10 / (x + 1)", 0)}


def sources(root):
    return {key: rebuild.regular(root / f"crates/fai-driver/src/{key}.rs").read_text(encoding="utf-8")
            for key in ("build_tests", "cache")}


def fixtures(files):
    """Read only the literal inputs; neither compiler supplies expected results."""
    source = files["cache"]
    [helper, caller] = [json.loads(s) for s in re.findall(r'const (?:HELPER|CALLER): &str = (".*");', source)]
    [constants] = re.findall(r'("module Constants\\n[^"]+")', source)
    [worker] = re.findall(r'("module Main\\nrepeat : Int[^"]+")', source)
    [operator] = re.findall(r'fn unsupported_construct_blocks_the_build\(\).*?indoc!\s*\{r#"\n(.*?)"#',
                            files["build_tests"], re.S)
    check(helper.count("then " + LEAF) == 1 and "Helper.sink a" in caller and "let lt = (<)" in operator,
          "changed driver fixture")
    return {"worker": [json.loads(worker)], "operator": [textwrap.dedent(operator)],
            "probe": [MAIN, helper, caller, json.loads(constants)]}


def variant(inputs, branch):
    main, helper, caller, constants = inputs
    return [main, helper.replace("then " + LEAF, "then " + BRANCHES[branch]), caller, constants]


def profile(tools, directory, inputs):
    # Only the supplied build identity changes. Place the original worker's
    # marker under the incompatible key, then run two new compiler processes.
    other = replace(tools, identity=rebuild.digest([tools.identity, "opposite-profile"]))
    foreign = cold.run(other, directory, inputs, "opposite", clean=True)
    key = foreign["objects"]["Main.repeat"][0]
    cache = directory / "active.cache"
    cache.mkdir()
    (cache / key).write_bytes(MARKER)
    first = cold.run(tools, directory, inputs, "first")
    second = cold.run(tools, directory, inputs, "second")
    return [foreign, first, second]


def check_profile(inputs, builds):
    foreign, first, second = builds
    cold.checked(foreign, inputs, {})
    key = foreign["objects"]["Main.repeat"][0]
    count = len(first["objects"])
    prior = {key: hashlib.sha256(MARKER).hexdigest()}
    same("ordinary build misses", [0, count], cold.checked(first, inputs, prior))
    same("restored cache hits", [count, 0], cold.checked(second, inputs, first["cache"]))
    same("cached program", first["program"], second["program"])
    same("array program results", ["100\n"] * 3, [build["output"] for build in builds])
    check(foreign["cache"].keys().isdisjoint({item[0] for item in first["objects"].values()}),
          "different build identities shared an object key")
    def contents(build):
        return {name: item[1] for name, item in build["objects"].items()}
    same("same code in separate partitions", contents(foreign), contents(first))
    same("restored objects", contents(first), contents(second))
    return {"incompatible": key, "ordinary": first["objects"]["Main.repeat"][0], "objects": count}


def check_builders(inputs, mode, builds):
    same("recursive builder revisions", sorted([*BRANCHES, "clean"]), sorted(builds))
    previous, prior = None, {}
    for label in (*BRANCHES, "clean"):
        branch = "external" if label == "clean" else label
        current = builds[label]
        cold.checked(current, variant(inputs, branch), {} if label == "clean" else prior)
        token = branch == "variable" or (mode == "no-static" and branch != "external")
        cold.caller(current, token, output="67\n" if branch == "edited" else "3\n")
        if previous and label != "clean":
            same("caller cache hit", previous[0] == token, current["objects"][cold.PROBE][0] == previous[1])
            check(current["objects"]["Main.work"][2], "unaffected entry was recompiled")
        previous, prior = (token, current["objects"][cold.PROBE][0]), current["cache"]
    same("restored caller", builds["literal"]["objects"][cold.PROBE][:2],
         builds["restored"]["objects"][cold.PROBE][:2])
    same("fresh and incremental callers", cold.caller(builds["external"], False), cold.caller(builds["clean"], False))
    return {key: builds[key]["objects"][cold.PROBE][0] for key in BRANCHES}


def counters(build):
    stats = build["counters"]
    scalar.allocation_report(b"fai-allocation-stats: " + rebuild.canonical(stats))
    count = stats["allocations"]
    check(type(count) is int and count >= 0, "invalid builder allocation count")
    return count


def costs(report, inputs):
    """The first update copies a permanent pair. Later updates can use the one carried owner."""
    variable = report["default"]["variable"]
    disabled = report["no-tokens"]
    data = variant(inputs, "variable")
    cold.checked(disabled, data, {})
    cold.caller(disabled, False)
    longer = report["long"]
    cold.checked(longer, [MAIN.replace("work 64", "work 16384"), *data[1:]], {})
    same("long-running caller", cold.caller(variable, True), cold.caller(longer, True))
    shared = report["shared"]
    cold.checked(shared, [SHARED, *data[1:]], {})
    cold.caller(shared, True, output="106\n")
    counts = [counters(build) for build in (variable, disabled, longer)]
    check(counts[0] == counts[2] and counts[1] == counts[0] + 63, "incorrect recursive builder allocation cost")
    peaks = {key: variable["counters"][key] for key in ("peakLiveObjects", "peakLiveBytes", "peakBackingBytes")}
    check(all(type(n) is int and n > 0 and n == longer["counters"][key] for key, n in peaks.items()),
          "recursive builder storage grew with the iteration count")
    return counts, peaks


def pipeline_sources(suite):
    sequence, expression, _ = PIPELINES[suite]
    main = (f"module Main\nlet run n = {sequence}.sum ({sequence}.map Helper.step ({sequence}.range 0 n))\n"
            "public main : Runtime -> Unit / { Console }\n"
            "let main r = r.console.writeLine (Int.toString (run 1024))\n")
    return [main, f"module Helper\npublic step : Int -> Int\nlet step x = {expression}\n"]


def pipelines(tools, folder):
    """Run JIT and native code with identical inputs and a disabled-fusion control."""
    result = {}
    for suite in PIPELINES:
        texts = pipeline_sources(suite)
        paths = [folder / "Main.fai", folder / "Helper.fai"]
        for path, text in zip(paths, texts, strict=True):
            path.write_bytes(text.encode())
        runs = {}
        for mode in ("default", "no-fusion"):
            label = suite + "-" + mode
            native = cold.run(tools, folder, texts, label, clean=True, mode=mode, measure=True)
            worker = tools.worker("run", folder / (label + "-jit"), paths, mode=mode)
            check(worker["ok"] and not worker["stderr"] and not worker["compilation"]["diagnostics"],
                  "cross-module pipeline failed to run")
            runs[mode] = {"native": native, "jit": worker["stdout"]}
        result[suite] = runs
    return result


def check_pipelines(results):
    same("pipeline programs", sorted(PIPELINES), sorted(results))
    summary = {}
    for suite, runs in results.items():
        same("fusion control", ["default", "no-fusion"], sorted(runs))
        texts = pipeline_sources(suite)
        expected = sum(10 // (x + 1) if suite == "partial" else x + 1 for x in range(1024))
        allocations = {}
        for mode, record in runs.items():
            native = record["native"]
            cold.checked(native, texts, {})
            same("pipeline output", [f"{expected}\n"] * 2, [record["jit"], native["output"]])
            check("Helper.step" in native["objects"], "the callback must retain its external entry")
            loops = [n for n in native["objects"] if n.startswith("Main.run$loop$")]
            if mode == "default":
                same("fused loop count", 2 if suite == "partial" else 1, len(loops))
            allocations[mode] = counters(native)
        saving = allocations["no-fusion"] - allocations["default"]
        same("allocation difference on the same pipeline", PIPELINES[suite][2], saving)
        summary[suite] = allocations
    return summary


def verify(folder, expected):
    report = json.loads(rebuild.regular(folder / "comparisons.json").read_bytes())
    same("driver fixture sources", expected, rebuild.digest(report["sources"]))
    inputs = fixtures(report["sources"])
    profile_result = check_profile(inputs["worker"], report["profile"])
    cold.checked(report["operator"], inputs["operator"], {}, entry="M.main")
    same("first-class comparison", "lt\n", report["operator"]["output"])
    keys = {mode: check_builders(inputs["probe"], mode, report[mode]) for mode in ("default", "no-static")}
    counts, peaks = costs(report, inputs["probe"])
    return {"profile": profile_result, "callerKeys": keys, "allocations": counts, "peaks": peaks,
            "pipelines": check_pipelines(report["pipelines"]),
            "report": rebuild.digest(report),
            "differences": ["build_tests::unsupported_construct_blocks_the_build",
                            "cache::tests::changed_reuse_metadata_matches_clean_key_and_object"]}


def qualify(root, tools, folder):
    folder.mkdir()
    files = sources(root)
    inputs = fixtures(files)
    report = {"sources": files}
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        work = Path(tmp)
        report["profile"] = profile(tools, work, inputs["worker"])
        report["operator"] = cold.run(tools, work, inputs["operator"], "operator", clean=True)
        for mode in ("default", "no-static"):
            directory = work / mode
            directory.mkdir()
            builds = {}
            for key in (*BRANCHES, "clean"):
                texts = variant(inputs["probe"], "external" if key == "clean" else key)
                builds[key] = cold.run(tools, directory, texts, key, clean=key == "clean", mode=mode,
                                        measure=key == "variable" and mode == "default")
            report[mode] = builds
        variable = variant(inputs["probe"], "variable")
        report["no-tokens"] = cold.run(tools, work, variable, "ordinary", clean=True, mode="no-tokens", measure=True)
        report["long"] = cold.run(tools, work, [MAIN.replace("work 64", "work 16384"), *variable[1:]],
                                  "long", clean=True, measure=True)
        report["shared"] = cold.run(tools, work, [SHARED, *variable[1:]], "shared", clean=True)
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        report["pipelines"] = pipelines(tools, Path(tmp))
    rebuild.write(folder / "comparisons.json", report)
    return verify(folder, rebuild.digest(sources(root)))
