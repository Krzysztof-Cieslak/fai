"""Replay persistent object-cache assertions with one fresh Fai process per build."""

import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

import bootstrap_history as history
from bootstrap_native import check, run_json
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import bootstrap_scalar as scalar
import compiler


BINARY = "fai-tests::persistent_cache"
DRIVER = "fai-driver"
DRIVER_WORKER = "cache::tests::opposite_profile_worker"
DRIVER_IMAGES = {
    "build_tests::builds_and_runs_a_cross_module_program": "native",
    "build_tests::builds_and_runs_native_executable": "native",
    "build_tests::colliding_source_names_stay_distinct_in_jit": "jit",
    "build_tests::colliding_source_names_stay_distinct_in_native_objects": "native",
    "build_tests::division_by_a_variable_zero_aborts_at_runtime": "native",
    "build_tests::division_by_zero_aborts_at_runtime": "native",
    "build_tests::jit_compile_applies_a_named_function": "jit",
    "build_tests::remainder_by_zero_aborts_at_runtime": "native",
    "build_tests::wire_bundle_reconstructs_distinct_native_names": "worker",
}
KINDS = {"coldBuild", "coldStats", "coldCount", "cachedCaller"}
ORDINARY = "second_cold_build_reuses_cached_objects"
REPLACE = "changed_source_is_not_served_a_stale_object"
ADDING = "adding_callee_reuse_invalidates_the_cached_caller"
REMOVING = "removing_callee_reuse_invalidates_the_cached_caller"
REUSE = [("coldBuild", "before"), ("coldBuild", "after"), ("cachedCaller", "probe"), ("coldBuild", "clean")]
STEPS = {
    ORDINARY: [("coldBuild", "prog1"), ("coldStats", "prog1"), ("coldCount", "prog1"),
               ("coldBuild", "prog2"), ("coldStats", "prog2")],
    REPLACE: [("coldBuild", "p1"), ("coldBuild", "p2")],
    ADDING: REUSE, REMOVING: REUSE,
}
PROBE = "Probe.probe"
SINK = "Helper.sink"


def driver_cases(available):
    """The original executable and closure assertions run in the separate image target."""
    selected = {n for n in available if n.startswith(("cache::tests::", "build_tests::"))}
    check(DRIVER_IMAGES.keys() <= selected and DRIVER_WORKER in selected, "missing driver cache or build tests")
    return sorted(selected - DRIVER_IMAGES.keys())


def driver_receipt(folder, names):
    """A direct worker invocation must have executed its body, including the native program."""
    record = json.loads(rebuild.regular(folder / "profile.json").read_bytes())
    same("driver test selection", driver_cases(record["names"]), sorted(names))
    check(record["names"] == sorted(set(record["names"])) and record["worker"] == DRIVER_WORKER
          and history.digest(record["program"]) and history.digest(record["incompatible"])
          and record["stdout"] == "100\n", "missing opposite-profile worker evidence")
    return record


def capture_driver(folder, directory, names):
    marker = b"incompatible-profile-object"
    [entry] = [file for file in (directory / "cache/objects").glob("*/*.o")
               if rebuild.regular(file).read_bytes() == marker]
    check(entry.parent.name == entry.stem[:2], "wrong cache shard for the incompatible object")
    program = rebuild.regular(directory / "program")
    outcome = subprocess.run([program], check=True, capture_output=True, timeout=30)
    check(not outcome.stderr and entry.read_bytes() == marker, "changed incompatible object or worker error")
    rebuild.write(folder / "profile.json", {"names": names, "worker": DRIVER_WORKER, "incompatible": entry.stem,
                                           "program": compiler.file_digest(program), "stdout": outcome.stdout.decode()})
    driver_receipt(folder, driver_cases(names))


def run(tools, folder, inputs, label, *, clean=False, mode="default", measure=False):
    """Each new output directory shares just its cache with earlier active builds."""
    work = folder / (("fresh-" + label if clean else "active") + "." + label)
    cache = work.with_suffix(".cache")
    paths = []
    for i, source in enumerate(inputs):
        path = folder / f"source-{i}.fai"
        path.write_bytes(source.encode())
        paths.append(path)
    row = scalar.validated(run_json([*tools("build", mode, work), "--", *paths]))
    check(row["ok"] and row["program"] and row["objects"], "failed cold build")
    program = rebuild.regular(Path(row["program"]))
    result = subprocess.run([program], capture_output=True, check=True, timeout=30)
    check(not result.stderr, "unexpected cold build stderr")
    objects = {}
    for obj in row["objects"]:
        key = obj["key"]
        check(not obj["memory"] and history.digest(key), "in-process hit during cold build")
        file = rebuild.regular(Path(obj["object"]))
        raw = file.read_bytes()
        stored = rebuild.regular(cache / key).read_bytes()
        check(stored == hashlib.sha256(key.encode() + raw).digest() + raw, "corrupt cached object")
        objects[obj["name"]] = [key, hashlib.sha256(raw).hexdigest(), obj["hit"]]
        if obj["name"] == PROBE:
            # Keep the actual relocatable object, including its callee reference.
            objects[PROBE].append(stored.hex())
    inventory = {p.name: compiler.file_digest(rebuild.regular(p)) for p in cache.iterdir()}
    record = {"inputs": rebuild.digest(inputs), "objects": objects, "cache": inventory,
              "output": result.stdout.decode(), "program": compiler.file_digest(program)}
    if measure:
        import bootstrap_services
        output, stats = bootstrap_services.execute(program)
        check(output == result.stdout and compiler.file_digest(program) == record["program"],
              "measured program changed")
        record["counters"] = stats["counters"]
    return record


def sources(case):
    files = dict(case["files"])
    check(case["library"] == "sdk" and case.get("query") and files, "invalid cache input")
    if len(files) == 1:
        return list(files.values())
    same("cache source files", ["Helper.fai", "Main.fai", "Probe.fai"], sorted(files))
    return [files["Main.fai"], files["Helper.fai"], files["Probe.fai"]]


def transition(inputs, token):
    # Both original edits fold to identical code in Fai: a small literal
    # binding expands before reuse selection. Exercise a real convention
    # change in both directions as well, keeping the caller byte-identical.
    main, helper, probe = inputs
    head, marker, body = helper.partition("let sink x =")
    check(marker and "sink (x - 1)" in body, "missing recursive cache fixture")
    branch = "" if token else "if x < 0 then { a = 0, b = 0 } else "
    return [main, head + marker + " " + branch + "{ a = x, b = x }\n", probe]


def checked(build, inputs, prior, *, entry="Main.main"):
    same("cold build inputs", rebuild.digest(inputs), build["inputs"])
    objects = build["objects"]
    check(entry in objects and "$launcher" in objects and history.digest(build["program"]),
          "incomplete cold build")
    hits = 0
    keys = set(prior)
    for name, row in objects.items():
        key, content, hit = row[:3]
        check(history.digest(key) and history.digest(content) and hit is (key in prior),
              "inconsistent disk hit")
        hits += hit
        keys.add(key)
        if name == PROBE:
            packed = bytes.fromhex(row[3])
            data = packed[32:]
            check(data.startswith(b"\x7fELF") and hashlib.sha256(data).hexdigest() == content
                  and packed[:32] == hashlib.sha256(key.encode() + data).digest()
                  and hashlib.sha256(packed).hexdigest() == build["cache"][key],
                  "caller bytes disagree with the persistent store")
    store = build["cache"]
    check(store.keys() == keys and all(map(history.digest, store.values()))
          and prior.items() <= store.items(), "incomplete or modified disk cache")
    return [hits, len(objects) - hits]


def caller(build, token, *, output="3\n"):
    packed = bytes.fromhex(build["objects"][PROBE][3])
    symbol = "ff_" + hashlib.sha256(SINK.encode()).hexdigest() + "_"
    name = symbol + ("r2" if token else "") + "i_v"
    check(packed.count(symbol.encode()) == packed.count(name.encode()) == 1
           and build["output"] == output, "wrong callee convention in the actual caller")
    return packed.hex()


def validate(test, inputs, observed):
    same("cold build queries", STEPS[test], [(c["kind"], c["name"]) for c in inputs])
    prior, active = {}, {}
    for case, record in zip(inputs, observed, strict=True):
        kind, name = case["kind"], case["name"]
        data = sources(case)
        facts = record["evidence"]
        if kind == "coldBuild":
            build = facts["build"]
            stats = checked(build, data, {} if name == "clean" else prior)
            prior = build["cache"]
            active[name] = build
            answer = build["output"]
            same("native output", case["expected"], answer)
        elif kind == "cachedCaller":
            fresh = facts["fresh"]
            checked(fresh, data, {})
            same("fresh and cached inputs", active["after"]["inputs"], fresh["inputs"])
            answer = caller(fresh, False) == caller(active["after"], False)
            same("constant expansion", caller(active["before"], False), caller(fresh, False))
            same("unchanged callee after literal expansion", active["before"]["objects"][SINK][:2],
                 active["after"]["objects"][SINK][:2])
            adding = test == ADDING
            first, second, clean = facts["transition"]
            checked(first, transition(data, not adding), {})
            changed = transition(data, adding)
            checked(second, changed, first["cache"])
            checked(clean, changed, {})
            check(caller(first, not adding) != caller(second, adding) == caller(clean, adding)
                  and not second["objects"][PROBE][2] and second["objects"]["Main.main"][2],
                  "reuse change did not rebuild exactly the affected caller")
        else:
            same("cache statistic inputs", active[name]["inputs"], rebuild.digest(data))
            answer = stats if kind == "coldStats" else len(prior)
        same("observed cache answer", answer, facts["answer"])
    if test == ORDINARY:
        same("second build cache", active["prog1"]["cache"], active["prog2"]["cache"])
    if test == REPLACE:
        check(active["p1"]["objects"]["Main.main"][0] != active["p2"]["objects"]["Main.main"][0],
              "a changed entry reused its old key")
    if test in (ADDING, REMOVING):
        first, second = (sources(inputs[index]) for index in (0, 1))
        expanded, bound = (first, second) if test == REMOVING else (second, first)
        check("then { a = 0, b = 0 }" in expanded[1] and
              bound == [expanded[0], expanded[1].replace("then { a = 0, b = 0 }", "then zero"), expanded[2]],
              "expected the original callee reuse edit")
        same("clean revision", second, sources(inputs[-1]))
        same("clean caller", caller(active["after"], False), caller(active["clean"], False))


def replay(tools, folder, inputs):
    test = inputs[0]["test"]
    observed = []
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        directory = Path(tmp)
        for case in inputs:
            name, kind = case["name"], case["kind"]
            check((kind, name) == STEPS[test][len(observed)], "unexpected cache operation")
            data = sources(case)
            if kind == "coldBuild":
                build = run(tools, directory, data, name, clean=name == "clean")
                facts = {"build": build, "answer": build["output"]}
            elif kind == "cachedCaller":
                fresh = run(tools, directory, data, name, clean=True)
                adding = test == ADDING
                control = directory / "control"
                control.mkdir()
                trials = [run(tools, control, transition(data, not adding), "before"),
                          run(tools, control, transition(data, adding), "after"),
                          run(tools, control, transition(data, adding), "clean", clean=True)]
                facts = {"fresh": fresh, "transition": trials,
                         "answer": fresh["objects"][PROBE][3] == build["objects"][PROBE][3]}
            else:
                hits = sum(item[2] for item in build["objects"].values())
                stats = [hits, len(build["objects"]) - hits]
                facts = {"answer": stats if kind == "coldStats" else len(build["cache"])}
            observed.append({"kind": kind, "input": rebuild.digest(case), "assertions": {kind: 1},
                             "evidence": facts})
    validate(test, inputs, observed)
    return {"status": "observed", "observations": observed}
