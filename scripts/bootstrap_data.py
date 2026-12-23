"""Differential and space checks for data, generated loops and native layouts."""

import json
from pathlib import Path
import subprocess
import tempfile

import bootstrap_functional as functional
import bootstrap_native
import bootstrap_scalar as scalar
import compiler
from bootstrap_native import check, run_json


FIXTURES = {
    "Records": ("100042\n42\nβ\nα\n7\n", []),
    "FloatWords": (
        "-9223372036854775808\n4596373779694328218\n1\n4845873199050653696\n"
        "9218868437227405312\n-2251799813685125\n4613937818241073152\n"
        "9221120237041090683\n4607182418800017408\n4635611391447793664\n"
        "4613937818241073152\n-4616189618054758400\n4845873199050653696\n"
        "-9223372036854775808\n😀\n", ["no-native", "no-inline"]),
    "Arrays": ("10010\n10\n1240\n501\n-9223372036854775808\n", ["shadow-bounds"]),
    "Buffers": ("αλλλ:λλ\n4097\n2049\n7\nbad\n😀\na/β/c\n-9223372036854775808\nok\n",
                ["no-native"]),
    "Bounds": ("0\n-9223372036854775808\n-1\n7\n8\n-2251799813680588\n383\n"
               "9223372036854775807\n-9223372036854775808\n1\n0\n9223372036854775807\n4\n",
               ["no-native", "no-bounds", "shadow-bounds"]),
    "Aggregate": ("100005.0\n9221120237041090683\n-9223372036854775808\nequal\n"
                  "9221120237041090683\nvalue:new\n", ["no-spread"]),
    "Combinators": ("2500400001\n1666683333\n4200000\n0\n78\n9\n0\n-5\n20\n",
                    ["no-fusion", "no-callbacks", "no-collections", "shadow-bounds"]),
    "SharedParticles": ("50.0\n60.0\n2.0\n8.0\n2.0\n", ["no-map-reuse", "shadow-bounds"]),
    "SequenceOrder": ("3\n1\n2\n3\n21\n22\n23\n31\n33\n64\n10\n0\n2\n10\n11\n11\n"
                      "4\n5\n6\n14\n15\n16\n45\n4\n5\n6\n14\n15\n16\n45\n0\n99\n0\ndone\n",
                      ["no-fusion", "no-callbacks"]),
}

ALGORITHMS = {
    "VecMat": ("0.24864864864864855\n", ["no-spread"]),
    "MapSum": ("2249998500000\n", ["no-fusion", "no-callbacks"]),
    "MapSumShared": ("3374997750000\n", ["shadow-bounds"]),
    "FloatMatrixMultiply": ("3936960.0\n", ["no-native", "shadow-bounds"]),
    "MatrixMultiply": ("3936960\n", []),
    "Particles": ("19.4173946486262\n", ["no-map-reuse", "no-callbacks", "shadow-bounds"]),
    "NBody": ("35182.23931498507\n", []),
    "SpectralNorm": ("1.2742241481294836\n", []),
    "PrngXorshift": ("2955551193493477839\n", []),
    "StringBuild": ("2000001\n", []),
    "StringSlice": ("2000000\n", []),
    "WordCount": ("388890\n", []),
}


def validate_layout(layout):
    functional.validate_layout(layout)
    check(layout["array"] == {"length": 24, "elements": 32}
          and layout["int"] == layout["float"] == 24
          and layout["compact"] == {"fields": 8, "bit": 1 << 63, "countShift": 59,
                                    "scalarShift": 51, "tagShift": 40},
          "incompatible array or scalar field layout")


def generated(names):
    return sorted(name for name in names if "$loop$" in name)


def audit(candidate, oracle, sdk, files, mode, expected):
    projection = run_json([candidate, "data", "audit", mode, sdk, *files])
    groups = projection.get("definitions", {})
    names = set(groups)
    loops = generated(names)
    check(names - set(loops) == expected and loops, f"{mode}: incomplete ownership projection")
    for loop in loops:
        check(loop.rsplit("$loop$", 1)[0] in expected, f"unknown loop owner {loop}")
    answer = run_json([oracle, "verify-blocks"], input=json.dumps(projection).encode())
    count = sum(len(fn["blocks"]) for group in groups.values() for fn in group)
    check(answer == {"schemaVersion": 1, "blocks": count} and count > 0,
          "incomplete independent ownership verification")
    return {"blocks": count, "definitions": len(groups), "generated": loops}


def types(candidate, oracle, sdk, files, source_id):
    actual = scalar.validated(run_json([candidate, "data", "check", sdk, *files]))
    check(actual["ok"], f"data checking failed: {actual['diagnostics']}")
    reference = run_json([oracle, "semantics", *files])
    check(reference["compiler"]["sourceId"] == source_id, "SDK and semantic reference differ")
    sources = {p.stem: p.read_text(encoding="utf-8") for p in files}
    selected = {**actual}
    for key in ["signatures", "locals"]:
        selected[key] = {k: v for k, v in actual[key].items() if k.partition(".")[0] in sources}
    functional.compare_types(reference, selected, sources)
    checks = {mode: audit(candidate, oracle, sdk, files, mode, set(actual["signatures"]))
              for mode in ("default", "no-spread", "no-callbacks", "shadow-bounds")}
    return {"signatures": selected["signatures"], "locals": selected["locals"],
            "reference": reference["definitions"], "ownership": checks}


def diagnostics(directory, binary, candidate, sdk):
    path = directory / "Bad.fai"
    observations = []
    for body in [
        "let f = [| 1, false |]",
        'let f = 1 ++ "a"',
        "let f = { x = 1 }.value",
        "let f = { x = 1, x = 2 }",
        "let f r = { r with x = 1, x = 2 }",
        "let f = Array.sum [| 1.0 |]",
        "let f = Bytes.unsafeGet true Bytes.empty",
        "let f x = Prim.arrayLength x",
        "let f = (true, 1) = (true, false)",
        "let f = Float.toInt 1.0 + 2.0",
    ]:
        source = f"module Bad\n// λ\n{body}\n"
        path.write_text(source, encoding="utf-8")
        rust = subprocess.run([binary, "--message-format=json", "--no-daemon", "check", path,
                               "--no-examples"], capture_output=True, timeout=30)
        check(rust.returncode == 1, f"reference accepted {body}")
        expected = [(d["code"], [d["primary"]["byteStart"], d["primary"]["byteEnd"]])
                    for d in json.loads(rust.stdout)["diagnostics"] if d["severity"] == "error"]
        row = scalar.validated(run_json([candidate, "data", "check", sdk, path]))
        result = [(d["code"], d["span"]) for d in row["diagnostics"]]
        check(expected and expected == result, f"{body}: Rust {expected}, Fai {result}")
        observations.append({"source": source, "diagnostics": result})
    return observations


def shapes(row):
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
        prefixes = [item for item in batch["data"] if [8, "FAI_PAP_DESC"] in item["relocations"]]
        if prefixes:
            result[obj["name"]]["prefixes"] = prefixes
        lambdas = {item["name"] for item in batch["data"] if not item["writable"] and not item["export"]
                   and [8, "FAI_CLOSURE_DESC"] in item["relocations"]}
        methods = [item for item in batch["data"] if item["name"].startswith("lit_")
                   and any(offset == 8 and target in lambdas for offset, target in item["relocations"])]
        if methods:
            result[obj["name"]]["methods"] = methods
    return result


def run_case(tools, binary, directory, path, text, modes):
    directory.mkdir()
    answer = text.encode()
    command = [binary, "--no-daemon", "--no-local", "--offline", "run", path]
    reference = subprocess.check_output(command, timeout=90)
    check(reference == answer, f"{path.stem}: reference {reference!r} != {answer!r}")
    runs = {}
    for mode in ["default", *modes]:
        row, evidence = functional.compile_mode(tools, directory / mode, [path], mode, answer)
        evidence["native"] = shapes(row)
        runs[mode] = evidence
    return {"source": compiler.file_digest(path), "runs": runs}


def verify_controls(cases):
    def stats(name, mode="default"):
        return functional.counters(cases, name, mode)

    def imports(name, mode):
        return {s for obj in cases[name]["runs"][mode]["native"].values() for s in obj["imports"]}

    def allocations(name, mode="default"):
        return stats(name, mode)["allocations"]

    check(allocations("VecMat") == 2 and allocations("VecMat", "no-spread") > 2_000_000,
          "Float products allocated in the register loop or the control did no work")
    signature = cases["VecMat"]["runs"]["default"]["native"]["VecMat.mulM"]["entry"]
    check(signature["params"] == ["f64"] * 8 and signature["returns"] == ["f64"] * 4
          and signature.get("tail") is True, "wide aggregate signature was lost")
    check(allocations("Aggregate", "no-spread") - allocations("Aggregate") >= 400_000,
          "the aggregate loop rebuilt its state on the heap")
    check(allocations("Particles") == 8 and
          allocations("Particles", "no-map-reuse") - allocations("Particles") == 600_000,
          "particle array or record cells were copied on each step")
    check(allocations("Particles", "no-callbacks") > 500_000, "callback control did no work")
    check(stats("SharedParticles")["arrayCopies"] == 2, "shared map inputs require two copies")
    check(stats("Arrays")["arrayCopies"] == 1, "array writes lost uniqueness")
    check("fai_bce_unsound_panic" in imports("Bounds", "shadow-bounds")
          and "fai_bce_unsound_panic" not in imports("Bounds", "default")
          and "fai_array_index_panic" in imports("Bounds", "no-bounds"),
          "shadow and ordinary bounds checks were not distinguished")
    check(allocations("Bounds", "no-native") - allocations("Bounds") >= 4_096,
          "direct Float appends must avoid element boxes")
    check(allocations("FloatMatrixMultiply", "no-native") - allocations("FloatMatrixMultiply")
          >= 2 * 90**3, "dot products re-boxed Float slots")
    check(stats("MapSum")["allocatedBytes"] < 128
          and stats("MapSum", "no-fusion")["allocatedBytes"] >= 12_000_000
          and 12_000_000 <= stats("MapSumShared")["allocatedBytes"] < 12_001_000,
          "fusion must retain exactly the shared source")
    dynamic = {"fai_apply_one", "fai_apply_n"}
    check(not dynamic.isdisjoint(imports("MapSum", "no-callbacks"))
          and dynamic.isdisjoint(imports("MapSum", "default")),
          "the specialized element operation retained indirect dispatch")
    check(allocations("Combinators") < 32 and allocations("Combinators", "no-fusion") > 100_000,
          "list or array stages failed to fuse")
    check(stats("StringBuild")["allocations"] < 40 and stats("StringSlice")["stringViews"] == 200,
          "text buffer growth or substring sharing regressed")
    check(allocations("PrngXorshift") == 1, "the full-width integer loop allocated")


def edits(tools, directory):
    directory.mkdir()
    path = directory / "Probe.fai"
    cases = [
        ("cold", "x + 1", 10, 1), ("warm", "x + 1", 10, 1),
        ("comment", "x + 1", 10, 1), ("helper", "x + 2", 14, 1),
        ("barrier", "12 / (x + 1)", 25, 2), ("error", "x + true", None, 0),
        ("repair", "x + 1", 10, 1),
    ]
    evidence = {}
    with scalar.session(tools, directory / "live") as live:
        for label, expression, answer, count in cases:
            prefix = "// moved λ\n" if label == "comment" else ""
            text = (f"module Probe\n{prefix}let shift x = {expression}\n"
                    "let compute n = Array.sum (Array.map shift (Array.range 0 n))\n"
                    "public main : Runtime -> Unit / { Console }\n"
                    "let main r = r.console.writeLine (Int.toString (compute 4))\n")
            path.write_text(text, encoding="utf-8")
            row, elapsed = scalar.request(live, "build", [path])
            with scalar.session(tools, directory / label) as clean:
                fresh, _ = scalar.request(clean, "build", [path])
            check(not any(o["hit"] for o in fresh["objects"]), "clean evaluation reused an object")
            observed = scalar.same_revision(row, fresh)
            loops = generated(observed["objects"])
            check(len(loops) == count, f"{label}: expected {count} generated loops, got {loops}")
            if answer is None:
                check(not row["ok"] and row["diagnostics"][0]["code"] == "FAI3001",
                      "invalid helper must block emission")
            else:
                for build in [row, fresh]:
                    check(build["ok"] and functional.checked_run(build["program"])[0] == f"{answer}\n".encode(),
                          f"{label}: incorrect native result")
                check(compiler.file_digest(Path(row["program"])) == compiler.file_digest(Path(fresh["program"])),
                      f"{label}: incremental executable differs from a clean build")
            misses = [obj["name"] for obj in row["objects"] if not obj["hit"]]
            work = row["work"]
            if label in {"comment", "warm"}:
                check(work["inference"] == work["objects"] == 0 and not misses,
                      f"{label}: unexpected semantic work")
            if label == "warm":
                check(work["executions"] == work["edges"] == 0, "unchanged request ran queries")
            if label == "helper":
                check(sorted(misses) == loops, f"helper body edit rebuilt {misses}, expected {loops}")
            if label == "repair":
                check(observed == evidence["cold"]["observations"] and not misses,
                      "repair did not restore the original artifacts")
            evidence[label] = {"work": work, "roundTripNs": elapsed, "source": text,
                               "misses": misses, "observations": observed}
    return evidence


def traps(tools, directory):
    directory.mkdir()
    failures = {}
    for name, expression, message in [
        ("negative", "Array.unsafeGet (-1) [| 1 |]", b"array index out of bounds"),
        ("wide", "Bytes.unsafeGet 9223372036854775807 Bytes.empty", b"Bytes.unsafeGet: index out of bounds"),
        ("capacity", "Array.sum (Array.range 0 9223372036854775807)", b"allocation size exceeds"),
        ("oversized", "Array.sum (Array.withCapacity 1152921504606846972)", b"allocation size exceeds"),
        ("wrapped", "Array.sum (Array.withCapacity 2305843009213693952)", b"allocation size exceeds"),
        ("order", "Array.sum (Array.map (fun x -> mark r x) (Array.map (fun x -> 2 / x) "
                  "(Array.range (-1) 2)))", b"division by zero"),
    ]:
        path = directory / "Trap.fai"
        text = ("module Trap\nmark : Runtime -> Int -> Int / { Console }\n"
                "let mark r x =\n  let _ = r.console.writeLine \"too soon\"\n  x\n"
                "public main : Runtime -> Unit / { Console }\n"
                f"let main r = r.console.writeLine (Int.toString ({expression}))\n")
        path.write_text(text)
        failures[name] = {}
        for mode in ("default", "shadow-bounds", "no-collections"):
            args = tools("build", mode, directory / f"{name}-{mode}")
            row = scalar.validated(run_json([*args, "--", path]))
            check(row["ok"], f"{name} failed before execution: {row['diagnostics']}")
            result = subprocess.run([row["program"]], cwd=directory, capture_output=True, timeout=10)
            check(result.returncode != 0 and message in result.stderr and not result.stdout,
                  f"{name} {mode}: unexpected trap {result.stdout!r}, {result.stderr!r}")
            failures[name][mode] = result.stderr.decode()
    return failures


def short_runs(tools, binary, directory, root, cases):
    directory.mkdir()
    short = {}
    for name, steps, control in [("Particles", "100000", "no-map-reuse"),
                                 ("VecMat", "2000000", "no-spread")]:
        path = directory / f"{name}.fai"
        source = (root / "samples/algorithms" / path.name).read_text(encoding="utf-8")
        check(source.count(steps) == 1, f"{name}: changed iteration site")
        path.write_text(source.replace(steps, "100"), encoding="utf-8")
        expected = subprocess.check_output([binary, "--no-daemon", "run", path], timeout=90).decode()
        short[name] = run_case(tools, binary, directory / name, path, expected, [control])
        for mode in ["default", control]:
            low = functional.counters(short, name, mode)
            high = functional.counters(cases, name, mode)
            check(high["peakLiveObjects"] <= low["peakLiveObjects"]
                  and high["peakLiveBytes"] <= low["peakLiveBytes"] + 64
                  and high["peakBackingBytes"] <= low["peakBackingBytes"] + 65536,
                  f"{name} {mode}: live or backing storage grew with the iteration count")
    return short


def run(root, out, candidate, adapter, sdk, metadata, linker, binary, oracle):
    validate_layout(json.loads((sdk / "runtime-abi.json").read_bytes()))
    reference = run_json([binary, "build-info"])
    source_id = metadata["compiler"]["sourceId"]
    check(reference["sourceId"] == source_id, "data checks require the current reference compiler")
    identity, digest = bootstrap_native.tool_identity(candidate, adapter, sdk)

    def tools(action, mode, directory):
        return [candidate, "data", action, mode, adapter, digest, directory.with_suffix(".cache"),
                directory, linker["path"], sdk, *metadata["nativeFlags"]]

    fixtures = root / "bootstrap/fixtures/data"
    files = sorted(fixtures.glob("*.fai"))
    check({f.stem for f in files} == FIXTURES.keys(), "missing or untested data fixture")
    semantics = types(candidate, oracle, sdk, files, source_id)
    cases = {}
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        directory = Path(tmp)
        negative = diagnostics(directory, binary, candidate, sdk)
        for sources, specs in [(fixtures, FIXTURES), (root / "samples/algorithms", ALGORITHMS)]:
            for name, (text, modes) in specs.items():
                cases[name] = run_case(tools, binary, directory / name, sources / f"{name}.fai",
                                       text, modes)
        verify_controls(cases)
        short = short_runs(tools, binary, directory / "short", root, cases)
        changes = edits(tools, directory / "edits")
        faults = traps(tools, directory / "faults")
    return {"schemaVersion": 1, "tools": identity, "identity": digest, "reference": reference,
            "linker": linker, "semantics": semantics, "cases": cases, "negative": negative,
            "edits": changes, "faults": faults, "short": short}
