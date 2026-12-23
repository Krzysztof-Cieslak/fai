"""Compare checked functional programs and the lifetime of their native values."""

import copy
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

import bootstrap_native
import bootstrap_scalar
import compiler
from bootstrap_native import check, run_json


def validate_layout(layout):
    header = layout["header"]
    check(layout["wordBytes"] == 8 and layout["unit"] == 1 and layout["compact"]["fields"] == 8
          and (header["rc"], header["descriptor"], header["size"]) == (0, 8, 16)
          and header["immortal"] == 1 << 38 and header.get("shared") == 1 << 39
          and header.get("stateMask") == (1 << 40) - 1
          and layout["string"]["length"] == 24 and layout["string"]["bytes"] == 32
          and layout["closure"] == {"arity": 32, "captures": 40, "code": 24, "env": 48},
          "incompatible runtime object or closure layout")


def variables(text):
    """Rename in first-occurrence order across the whole binder vector."""
    names = {}

    def name(match):
        spelling = match.group()
        return f"'{names.setdefault(spelling, len(names))}"

    return re.sub(r"'[a-z][0-9]*", name, text)


def local_vector(items):
    def field(ty):
        depth = 0
        for i, ch in enumerate(ty):
            if ch in "({":
                depth += 1
            elif ch in ")}":
                depth -= 1
            elif depth == 0 and (ty.startswith("->", i) or ch == "*"):
                return f"({ty})"
        return ty
    ordered = sorted(items, key=lambda pair: pair[0])
    return [key for key, _ in ordered], " * ".join(field(ty) for _, ty in ordered)


def compare_types(reference, actual, sources):
    check(actual["ok"], f"Fai type errors: {actual['diagnostics']}")
    definitions = reference["definitions"]
    check(definitions.keys() == actual["signatures"].keys() == actual["locals"].keys(),
          "different sets of checked definitions or local type observations")
    # Rust renders an ADT with its local name. Only drop a qualifier after
    # checking that this corpus has a single source for that spelling.
    owners = {"Option": "Prelude", "Result": "Prelude"}
    for module, source in sources.items():
        for ty in re.findall(r"^(?:public |internal )?type ([A-Z]\w*)", source, re.M):
            check(ty not in owners, f"ambiguous rendered type name {ty}")
            owners[ty] = module

    def normalize(text):
        for ty, owner in owners.items():
            text = re.sub(rf"\b{re.escape(owner)}\.{re.escape(ty)}\b", ty, text)
        return variables(text.replace(reference["runtime"], "Runtime").replace("()", "Unit"))

    for key, detail in definitions.items():
        signature = actual["signatures"][key]
        check(normalize(detail["type"]) == normalize(signature),
              f"{key}: Rust scheme {detail['type']} != Fai {signature}")
        names, vector = local_vector(actual["locals"][key])
        check(names == detail["names"], f"{key}: Rust binders {detail['names']} != Fai {names}")
        check(normalize(detail["locals"]) == normalize(vector),
              f"{key}: Rust locals {detail['locals']} != Fai {vector}")


def audit(oracle, candidate, files, mode, names):
    data = run_json([candidate, "functional", "audit", mode, *files])
    check(data.get("schemaVersion") == 1 and data.get("definitions", {}).keys() == names,
          f"missing ownership definitions: {data.get('error', 'check the selected sources')}")
    result = run_json([oracle, "verify-blocks"], input=json.dumps(data).encode())
    count = sum(len(fn["blocks"]) for group in data["definitions"].values() for fn in group)
    check(count > 0 and result == {"schemaVersion": 1, "blocks": count},
          "the reference did not check every ownership block")
    return data["definitions"]


def reject_corruption(oracle, program):
    changed = copy.deepcopy(program)
    [function] = changed["Lists.inc"]
    [block] = [b for b in function["blocks"] if any("reset" in op for op in b["steps"])]
    block["steps"] = [op for op in block["steps"] if "reset" not in op]
    invalid = json.dumps({"schemaVersion": 1, "definitions": changed}).encode()
    result = subprocess.run([oracle, "verify-blocks"], input=invalid, capture_output=True, timeout=30)
    check(result.returncode == 1 and b"Lists.inc" in result.stderr
          and b"unbound" in result.stderr, f"removed reset was not detected: {result.stderr!r}")


def checked_run(path):
    result = subprocess.run([path], env={**os.environ, "FAI_REPORT_ALLOCATIONS": "1",
                                         "FAI_REPORT_RSS": "1"},
                            check=True, capture_output=True, timeout=30)
    rss = [int(line.split(b": ")[1]) for line in result.stderr.splitlines()
           if line.startswith(b"fai-peak-rss-kib: ")]
    check(len(rss) == 1 and rss[0] > 0, "missing process RSS measurement")
    return result.stdout, bootstrap_scalar.allocation_report(result.stderr), rss[0]


def list_probe(root, directory, cc, sdk, metadata, row, mode):
    [obj] = [item for item in row["objects"] if item["name"] == "Lists.inc"]
    symbols = json.loads(obj["adapter"])["symbols"]
    direct = [s for s in symbols if re.fullmatch(r"ff_[a-f0-9]{64}_v_v", s)]
    check(len(direct) == 1 and set(symbols) == {direct[0], direct[0][:-4] + "_closure"},
          f"unexpected list exports: {symbols}")
    symbol = direct[0]
    probe = directory / "probe"
    subprocess.run([cc, "-std=c11", "-Wall", "-Wextra", "-Werror", "-O2",
                    f"-DFAI_LIST_DIRECT={symbol}", root / "bootstrap/list_probe.c", obj["object"],
                    sdk / "lib/libfai_runtime.a", "-o", probe, "-Wl,--gc-sections",
                    f"-L{sdk / 'lib'}", *metadata["nativeFlags"]], timeout=90, check=True)
    measurements = []
    for size in (0, 1, 50, 100000, "wide"):
        for ownership in ("unique", "shared"):
            observation = bootstrap_native.measure(probe, size, ownership, "increment")
            if size != "wide":
                multiplier = 1 if ownership == "unique" and mode == "default" else 2
                check(observation["counters"]["allocations"] == multiplier * size,
                      f"unexpected object count: {observation}")
            measurements.append(observation)
    return measurements


def compile_mode(tools, root, files, mode, expected):
    args = tools("build", mode, root)
    start = time.perf_counter_ns()
    row = bootstrap_scalar.validated(run_json([*args, "--", *files]))
    built = time.perf_counter_ns() - start
    check(row["ok"] and row["program"] and not any(o["hit"] for o in row["objects"]),
          f"expected an isolated native build: {row['diagnostics']}")
    start = time.perf_counter_ns()
    output, counters, rss = checked_run(row["program"])
    elapsed = time.perf_counter_ns() - start
    check(output == expected, f"{root.name}: expected {expected!r}, observed {output!r}")
    evidence = {"buildNs": built, "executionNs": elapsed, "output": output.decode(),
                "processPeakRssKiB": rss,
                "counters": counters, "transport": bootstrap_scalar.transport(row),
                "objects": bootstrap_scalar.evidence(row)["objects"]}
    return row, evidence


def counters(cases, name, mode="default"):
    return cases[name]["runs"][mode]["counters"]


def closure_controls(runs):
    normal = runs["default"]["counters"]
    heap = runs["no-stack"]["counters"]
    check(normal["partialAllocations"] == 1 and heap["partialAllocations"] == 2,
          "only the returned prefix should require independent storage")
    check(normal["closureAllocations"] == 1 and heap["closureAllocations"] == 3,
          "the escaping closure and the local callbacks need distinct lifetimes")


def borrow_controls(runs):
    # Returning a pattern binding transfers the field. Reading it for
    # arithmetic can borrow the parent through a later use in the caller.
    for mode, borrow in (("default", True), ("no-borrow", False)):
        facts = runs[mode]["ownership"]
        check(facts["Cells.incrementLeft"][0]["borrowed"] == [borrow]
              and facts["Cells.left"][0]["borrowed"] == [False],
              f"{mode}: the field inspection and the transfer have different ownership requirements")


def validate_controls(cases):
    check(counters(cases, "Shared")["allocations"] - counters(cases, "Unique")["allocations"] == 50,
          "sharing must require 50 additional cons cells")
    check(counters(cases, "Unique", "no-reuse")["allocations"]
          == counters(cases, "Shared", "no-reuse")["allocations"], "reuse control failed")
    check(counters(cases, "Transfer", "no-tokens")["allocations"]
          - counters(cases, "Transfer")["allocations"] == 100000, "missing forwarded-cell reuse")
    check(counters(cases, "Stack")["closureAllocations"] == 0
          and counters(cases, "Stack", "no-stack")["closureAllocations"] == 100000,
          "captured callbacks escaped their frame")
    closure_controls(cases["Functions"]["runs"])
    check(counters(cases, "Functions", "no-constructors")["allocations"]
          > counters(cases, "Functions")["allocations"], "no constructor was eliminated")
    normal = cases["Functions"]["runs"]["default"]["objects"]
    check(len(normal) < len(cases["Functions"]["runs"]["no-inline"]["objects"]),
          "helper inlining did not reduce reachable definitions")
    borrow_controls(cases["Transfer"]["runs"])


def fixed_space(tools, base, cases):
    short = {}
    for name, mode, literal, count, answer in [
        ("Transfer", "no-tokens", "100001", "101", b"43\n42\n33\n"),
        ("Stack", "no-stack", "100000", "100", b"5050\n"),
    ]:
        sources = cases[name]["sources"].copy()
        sources[name] = sources[name].replace(literal, count)
        directory = base / f"short-{name}"
        paths = bootstrap_scalar.project(directory, sources)
        short[name] = {}
        for setting in ("default", mode):
            _, evidence = compile_mode(tools, directory / setting, paths, setting, answer)
            short[name][setting] = evidence
            reference, actual = evidence["counters"], counters(cases, name, setting)
            check(actual["peakLiveObjects"] <= reference["peakLiveObjects"]
                  and actual["peakLiveBytes"] <= reference["peakLiveBytes"] + 64
                  and actual["peakBackingBytes"] <= reference["peakBackingBytes"] + 65536,
                  f"{name} {setting}: retained space grew with iterations")
    return short


def diagnostics(root, binary, candidate):
    path = root / "Negative.fai"
    observations = []
    for body in [
        "let omega x = x x",
        "let f x =\n  match x with\n  | Some y -> y",
        "let f x =\n  match x with\n  | _ -> true\n  | false -> false",
        "let f x =\n  match x with\n  | Some -> 0\n  | None -> 1",
        "let f x =\n  match x with\n  | Some a | None -> a",
        "let bad = [1, true]",
        "public id : 'a -> 'a\nlet id x = 42",
        "let f = identity = identity",
        "let f x = Absent.helper x",
        "let f = x + 1",
        "type T = T",
        "let x = [1] :: [true]",
    ]:
        source = f"module Negative\n// π\n{body}\n"
        path.write_text(source, encoding="utf-8")
        rust = subprocess.run([binary, "--message-format=json", "--no-daemon", "check", path,
                               "--no-examples"], capture_output=True, timeout=30)
        check(rust.returncode == 1, f"expected a rejected program: {body}")
        issues = json.loads(rust.stdout)["diagnostics"]
        expected = [(issue["code"], [issue["primary"]["byteStart"], issue["primary"]["byteEnd"]])
                    for issue in issues if issue["severity"] == "error"]
        candidate_row = bootstrap_scalar.validated(run_json([candidate, "functional", "check", path]))
        actual = [(issue["code"], issue["span"]) for issue in candidate_row["diagnostics"]]
        check(expected and expected == actual, f"{body}: Rust errors {expected} != Fai {actual}")
        observations.append({"source": source, "diagnostics": actual})
    return observations


def run(root, out, candidate, adapter, sdk, metadata, linker, binary, oracle):
    validate_layout(json.loads((sdk / "runtime-abi.json").read_bytes()))
    identity, digest = bootstrap_native.tool_identity(candidate, adapter, sdk)

    def tools(action, mode, directory):
        return [candidate, "functional", action, mode, adapter, digest, directory.with_suffix(".cache"),
                directory, linker["path"], sdk, *metadata["nativeFlags"]]

    def fixture(name):
        return (root / f"bootstrap/fixtures/functional/{name}.fai").read_text(encoding="utf-8")

    specs = [
        ("Polymorphism", [], None, []),
        ("Unique", ["Lists"], b"1325\n", ["no-reuse"]),
        ("Shared", ["Lists"], b"2600\n", ["no-reuse"]),
        ("Transfer", ["Cells"], b"43\n42\n33\n", ["no-tokens", "no-borrow"]),
        ("Stack", [], b"5000050000\n", ["no-stack"]),
        ("Mutual", [], b"ok\n", []),
        ("Order", ["Lists"], b"1\n2\n3\n11\n12\n13\n36\n4\n5\n4\n6\n", ["no-inline"]),
        ("Functions", ["Lists"], b"12\n42\n42\n12\n6\n9\n37\n42\n17\n0\n15\n-9223372036854775808\n"
         b"9223372036854775807\n1\n1\n1\n8\nend\n", ["no-stack", "no-inline", "no-constructors"]),
    ]
    cases = {}
    with tempfile.TemporaryDirectory(dir=out) as temp:
        for entry, modules, expected, controls in specs:
            directory = Path(temp) / entry
            sources = {name: fixture(name) for name in [entry, *modules]}
            files = bootstrap_scalar.project(directory, sources)
            reference = run_json([oracle, "semantics", *files])
            actual = bootstrap_scalar.validated(run_json([candidate, "functional", "check", *files]))
            compare_types(reference, actual, sources)
            check(reference["compiler"]["sourceId"] == metadata["compiler"]["sourceId"],
                  "SDK and semantic reference differ")
            if expected is not None:
                answer = subprocess.check_output([binary, "--no-daemon", "--no-local", "--offline",
                                                  "-C", directory, "run", "--bin", "demo"], timeout=90)
                check(answer == expected, f"{entry}: Rust reference disagrees with expected answer")
            results = {}
            for mode in ["default", *controls]:
                owned = audit(oracle, candidate, files, mode, actual["signatures"].keys())
                if expected is None:
                    results[mode] = {"ownership": owned}
                    continue
                workspace = directory / mode
                row, result = compile_mode(tools, workspace, files, mode, expected)
                result["ownership"] = owned
                if entry == "Unique":
                    if mode == "default":
                        reject_corruption(oracle, owned)
                    result["listProbe"] = list_probe(root, workspace, linker["path"], sdk,
                                                     metadata, row, mode)
                results[mode] = result
            cases[entry] = {"sources": sources, "reference": reference["definitions"],
                            "types": actual["signatures"], "locals": actual["locals"], "runs": results}
        short = fixed_space(tools, Path(temp), cases)
        negative = diagnostics(Path(temp), binary, candidate)
        small = bootstrap_scalar.changes(Path(temp) / "small", tools, 5)
        large = bootstrap_scalar.changes(Path(temp) / "large", tools, 50)
        bootstrap_scalar.compare_work(small, large)
    validate_controls(cases)
    return {"schemaVersion": 1, "tools": identity, "identity": digest, "linker": linker,
            "reference": run_json([binary, "build-info"]), "cases": cases, "short": short,
            "negative": negative, "edits": {"5": small, "50": large}}
