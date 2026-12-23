"""Independent semantic, native, worker and incremental checks for the Fai compiler."""

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

import bootstrap_data as data
import bootstrap_effects as effects
import bootstrap_equations as equations
import bootstrap_functional as functional
import bootstrap_native as native
from bootstrap_native import check, run_json
import bootstrap_scalar as scalar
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

    def worker(self, action, directory, files, options=(), args=(), mode="default"):
        command = [self.candidate, "program", action, mode, self.adapter, directory, self.sdk,
                   *options, *files]
        if args:
            command.extend(["--", *args])
        return worker(run_json(command))


def worker(row):
    check(row.get("schemaVersion") == 1 and isinstance(row.get("ok"), bool),
          f"invalid worker envelope: {row.get('error')}")
    compiled = scalar.validated(row["compilation"])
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


def compiler_files(root):
    source = root / "compiler/src"
    main = source / "Main.fai"
    files = [main, *sorted(set(source.rglob("*.fai")) - {main})]
    check(len(files) > 50 and all(p.is_file() and not p.is_symlink() for p in files),
          "missing compiler source files")
    return files


def audit(tools, oracle, files, expected, *, observe=None):
    projection = run_json([tools.candidate, "program", "audit", "default", tools.sdk, *files])
    groups = projection.get("definitions", {})
    check(projection.get("schemaVersion") == 1 and groups,
          f"missing ownership results: {projection.get('error')}")
    generated = data.generated(groups)
    check(set(groups) - set(generated) == expected
          and all(name.rsplit("$loop$", 1)[0] in expected for name in generated),
          "ownership coverage differs from checked definitions and generated loops")
    if observe is not None:
        observe(groups)
    count = sum(len(fn["blocks"]) for group in groups.values() for fn in group)
    answer = run_json([oracle, "verify-blocks"], input=json.dumps(projection).encode())
    check(answer == {"schemaVersion": 1, "blocks": count} and count > 0,
          "independent verifier did not accept all ownership blocks")
    return {"definitions": len(groups), "blocks": count, "generated": generated}


# The reference printer elides module names and renders open record tails
# anonymously. Only erase the reviewed names in this selection of modules.
QUALIFIED = (
    "Prelude.Clock", "Prelude.Console", "Prelude.FileSystem", "Prelude.Env", "Prelude.Random",
    "Prelude.Concurrency", "Prelude.Net", "Prelude.Tls", "Prelude.Option", "Prelude.Result",
    "Dict.Dict", "Set.Set", "HashDict.HashDict", "HashSet.HashSet", "Path.Path",
    "Secrets.Number", "Secrets.Point", "Secrets.Package", "Secrets.Box", "Choices.Step",
    "Effects.Reporter", "Forwarding.Reader", "Forwarding.Response",
)


def normalized(text):
    for name in QUALIFIED:
        text = re.sub(rf"\b{re.escape(name)}\b", name.split(".")[-1], text)
    text = re.sub(r"(\{ [^{}]*? : [^{}]*? \| )'[a-z]\d*( \})", r"\1_\2", text)
    return functional.variables(text.replace("()", "Unit"))


GENERALIZED = {
    ("Rows.main", "change"): "{ key : 'a | 'b } -> { key : Float | 'b }",
}


def compare_types(reference, observed):
    compilation = scalar.validated(observed["compilation"])
    check(observed["ok"] and compilation["ok"], f"unexpected types: {compilation['diagnostics']}")
    definitions = reference["definitions"]
    check(definitions.keys() == observed["definitions"].keys(), "different user definitions")
    qualified = compilation["signatures"]
    check(qualified["Rows.combine"] == "{ key : Int | 'a } -> { key : Int | 'b } -> Int"
          and qualified["Rows.bump"] == "Int -> { key : Int | 'a } -> { key : Int | 'a }",
          "distinct or shared record tails were lost")
    differences = {}
    rows = {}
    for key, expected in definitions.items():
        signature = qualified[key]
        check(normalized(expected["type"]) == normalized(signature),
              f"{key}: reference {expected['type']} != candidate {signature}")
        detail = observed["definitions"][key]
        locals_ = compilation["locals"][key]
        checked = []
        for name, ty in locals_:
            # The Rust compiler does not generalize local row variables.
            # Compare its concrete binder with the actual use, and pin the
            # additional quantified relationship separately.
            if (key, name) in GENERALIZED:
                uses = [use for use in detail["uses"] if use["name"] == name]
                check(ty == GENERALIZED[key, name] and len(uses) == 1,
                      f"{key}.{name}: invalid generalized binder or occurrence count")
                differences[key, name] = {"scheme": ty, "use": uses[0]}
                ty = uses[0]["type"]
            checked.append((name, ty))
        names, vector = functional.local_vector(checked)
        check(names == expected["names"], f"{key}: different local names")
        check(normalized(vector) == normalized(expected["locals"]),
              f"{key}: reference locals {expected['locals']} != candidate {vector}")
        rows[key] = {"signature": signature, "locals": locals_, "reference": expected["type"],
                     "referenceLocals": expected["locals"], **detail}
    check(differences.keys() == GENERALIZED.keys(), "missing local instantiation evidence")
    return {"definitions": rows, "generalized": {f"{k}.{n}": v for (k, n), v in differences.items()}}


TYPE_INPUTS = ("Rows", "OpaqueCalls", "Secrets", "CollectionIndex", "Boundaries", "Outcomes",
               "Choices", "Foreign", "Effects", "Forwarding", "Tasks")


def semantics(tools, oracle, sources, source_id):
    files = [sources / f"{name}.fai" for name in TYPE_INPUTS]
    reference = run_json([oracle, "semantics", *files])
    check(reference["compiler"]["sourceId"] == source_id, "semantic oracle and SDK differ")
    actual = run_json([tools.candidate, "program", "observe", tools.sdk, *files])
    result = compare_types(reference, actual)
    result["ownership"] = audit(tools, oracle, files, set(actual["compilation"]["signatures"]))
    return result


PROGRAMS = {
    "Rows": ("42\n42\n2\n42\n9\n100002\n2\naz\n100\n3.5\n", []),
    "OpaqueCalls": ("42.0\nsame\n", []),
    "RowClosures": ("once\n42\n42\n42\n42\n", ["no-inline"]),
    "CollectionIndex": ("42\nmissing\n9999\n42\n9999\n3\n", []),
    "Choices": ("receiver\nfactory\nargument\nmethod\n42\nreceiver\nfactory\nargument\nmethod\n40\n"
                "method\n42\n", ["no-dictionaries"]),
    "Effects": ("arguments\n3\n", []),
    "Forwarding": ("read\nstep\nstep\ndone\nprepared\ndelivered\n", ["no-inline"]),
    "Foreign": ("42\n2.5\ntrue\n42 λ\n2\n", []),
    "Tasks": ("42\n43\n40\n", []),
    "Boundaries": ("9223372036854775807\n9223372036854775807\n-1\n9223372036854775807\n42\n7\n"
                   "hello0hello0\n92233720368547758079223372036854775807\nequal\narray\nfloat\nnested\n",
                   ["no-options", "no-results"]),
    "ShadowSums": ("84\n", []),
    "Outcomes": ("20000400000\n", ["no-options", "no-results", "no-inline"]),
    "InterfaceDispatch": ("53333466666\n", ["no-dictionaries"]),
    "CapturedDispatch": ("select\nbound\nfirst\nsecond\n23\nselect\nbound\nfirst\nsecond\n-17\n79999800000\n",
                         ["no-dictionaries"]),
    "OptionPath": ("10195000\n", ["no-options"]),
    "FibMemo": ("483944808890094715\n", []),
    "FoldPipeline": ("640003200000\n", ["no-inline", "no-fusion"]),
    "AppliedValues": ("actual\n13\n13\n1.5\n0.5\n-9223372036854775807\n"
                      "initializer\nargument\n40\nstrict\n42\n", ["no-inline"]),
    "ScalarTransitions": ("-9223371536854275809\n25\n3\n2\n1\n6\n9223372036854775807\n"
                          "8\n0\n-3\n0.5\n0\nstep\nstep\nstep\n0.0\n", []),
    "Accumulation": ("4999950000\n4999950000\n41\n42\n24\n5000150000\n"
                     "-9223372036854675809\n1\n2\n3\n6\n1024\n", []),
}


def execute(program, args=(), *, timeout=60):
    env = {**os.environ, "FAI_REPORT_ALLOCATIONS": "1", "FAI_REPORT_RSS": "1"}
    start = time.perf_counter_ns()
    result = subprocess.run([program, *args], env=env, check=True, capture_output=True, timeout=timeout)
    elapsed = time.perf_counter_ns() - start
    rss = [int(line.split(b": ")[1]) for line in result.stderr.splitlines()
           if line.startswith(b"fai-peak-rss-kib: ")]
    check(len(rss) == 1 and rss[0] > 0, "missing process peak RSS")
    return result.stdout, {"counters": scalar.allocation_report(result.stderr),
                           "peakRssKiB": rss[0], "executionNs": elapsed}


def build(tools, directory, files, mode="default", extra=(), *, timeout=150):
    start = time.perf_counter_ns()
    command = tools("build", mode, directory)
    row = scalar.validated(run_json([*command, *extra, "--", *files], timeout=timeout))
    elapsed = time.perf_counter_ns() - start
    check(row["ok"] and row["program"] and not any(o["hit"] for o in row["objects"]),
          f"{directory.name}: expected isolated build, got {row['diagnostics'][:4]}")
    return row, {"buildNs": elapsed, "transport": scalar.transport(row),
                 "objects": scalar.evidence(row)["objects"], "native": data.shapes(row)}


def foreign(tools, source, directory):
    obj = directory / "foreign.o"
    lib = directory / "libboot_values.so"
    subprocess.run([tools.linker, "-fPIC", "-c", source, "-o", obj], check=True, timeout=45)
    subprocess.run([tools.linker, "-shared", obj, "-o", lib], check=True, timeout=45)
    (directory / "fai.toml").write_text(
        '[native]\nlibrary-dirs = ["."]\nlibraries = ["boot_values"]\n', encoding="utf-8")
    return [obj], ["--library", lib]


def program(tools, binary, root, directory, name):
    directory.mkdir()
    expected, controls = PROGRAMS[name]
    fixtures = root / "bootstrap/fixtures/services"
    module = fixtures / f"{name}.fai"
    if not module.is_file():
        module = root / "samples/algorithms" / f"{name}.fai"
    files = [Path(shutil.copyfile(module, directory / module.name))]
    if name == "OpaqueCalls":
        files.append(Path(shutil.copyfile(fixtures / "Secrets.fai", directory / "Secrets.fai")))
    args = ["", "a b", "λ"] if name == "Effects" else []
    extra, options = foreign(tools, fixtures / "foreign.c", directory) if name == "Foreign" else ([], [])
    command = [binary, "--no-daemon", "--no-local", "--offline", "run", "-C", directory,
               module.name, "--", *args]
    reference = subprocess.run(command, capture_output=True, timeout=90)
    if name == "RowClosures":
        # Local row generalization is confined to the experimental compiler.
        check(reference.returncode != 0 and reference.stderr.count(b"FAI3001") == 3,
              "review the reference's local row coverage")
        baseline = "explicit answer; Rust rejects three distinct local row instantiations"
    else:
        check(reference.returncode == 0 and reference.stdout == expected.encode(),
              f"{name}: reference result {reference.stdout!r}, {reference.stderr!r}")
        baseline = "Rust and explicit answer"
    jit = tools.worker("run", directory / "jit", files, options, args)
    check(jit["ok"] and jit["stdout"] == expected and not jit["stderr"],
          f"{name}: JIT failed: {jit.get('error', jit.get('stdout'))}")
    runs = {}
    for mode in ["default", *controls]:
        row, evidence = build(tools, directory / mode, files, mode, extra)
        output, usage = execute(row["program"], args)
        check(output == expected.encode(), f"{name} {mode}: got {output!r}")
        runs[mode] = {**evidence, **usage, "program": compiler.file_digest(Path(row["program"]))}
    return {"sources": {p.name: compiler.file_digest(p) for p in files}, "reference": baseline,
            "output": expected, "jitWork": jit["compilation"]["work"], "runs": runs}


def applied_values(runs):
    enabled = runs["default"]
    ordinary = runs["no-inline"]["counters"]
    measured = enabled["counters"]
    check(measured["closureAllocations"] == measured["partialAllocations"] == 0
          and ordinary["closureAllocations"] == 1_600_000 and ordinary["partialAllocations"] == 0
          and ordinary["allocations"] - measured["allocations"] == 1_600_000,
          "an applied scalar function value retained its closures")
    # Without inlining, both compositions are rebuilt on every iteration.
    # The partial application of shift 3 still has a single permanent image.
    transform = runs["no-inline"]["native"]["FoldPipeline.transform"]
    target = "ff_" + hashlib.sha256(b"FoldPipeline.shift").hexdigest() + "_closure"
    words = (1 << 38, 0, 48, 0, 1, 7)
    prefixes = transform.get("prefixes", [])
    check(len(prefixes) == 1 and not prefixes[0]["writable"] and not prefixes[0]["export"]
          and prefixes[0]["relocations"] == [[8, "FAI_PAP_DESC"], [24, target]]
          and bytes(prefixes[0]["bytes"]) == b"".join(word.to_bytes(8, "little") for word in words),
          "missing permanent prefix for shift 3")
    check(runs["no-fusion"]["counters"]["allocations"] - measured["allocations"] == 800_000,
          "the range producer was not fused independently")
    shapes = enabled["native"]
    loops = [v for name, v in shapes.items() if name.startswith("FoldPipeline.run$loop$")]
    check(len(loops) == 1 and {"fai_apply_n", "fai_apply_one"}.isdisjoint(loops[0]["imports"])
          and "FoldPipeline.transform" not in shapes and "FoldPipeline.shift" not in shapes,
          "the composed callback retained a call in the generated loop")


def dispatch_controls(closed, captured):
    """A closed method can be permanent even when its dispatch stays indirect."""
    indirect = {"fai_apply_n", "fai_apply_one"}
    for name, runs in (("InterfaceDispatch", closed), ("CapturedDispatch", captured)):
        loop = name + ".loop"
        enabled = runs["default"]["native"]
        disabled = runs["no-dictionaries"]["native"]
        check(loop in enabled and loop in disabled and name + ".pick" not in enabled
              and indirect.isdisjoint(enabled[loop]["imports"])
              and not indirect.isdisjoint(disabled[loop]["imports"]),
              f"{name}: missing indirect call control or retained dispatch")
    before = closed["default"]
    after = closed["no-dictionaries"]
    check(before["counters"]["allocations"] == after["counters"]["allocations"],
          "closed methods allocated during dispatch")
    for member in ("doubler", "incer", "negator"):
        owner = "InterfaceDispatch." + member
        methods = after["native"].get(owner, {}).get("methods", [])
        check(owner not in before["native"] and len(methods) == 1 and not methods[0]["writable"]
              and not methods[0]["export"] and len(methods[0]["relocations"]) == 1
              and bytes(methods[0]["bytes"]) == (1 << 63 | 1 << 59 | 1 << 38).to_bytes(16, "little"),
              f"{member}: missing permanent single-method instance in dispatch control")
    normal = captured["default"]["counters"]
    boxed = captured["no-dictionaries"]["counters"]
    check(normal["closureAllocations"] == 0 and boxed["closureAllocations"] == 400_002
          and boxed["allocations"] - normal["allocations"] == 400_002,
          "captured choices did not eliminate one closure per selection")


def outcome_controls(runs):
    # The default loop consumes the two producers in place. Switch off
    # helper expansion to inspect the same producers' direct entry layouts.
    ordinary = runs["default"]
    separate = runs["no-inline"]
    helpers = {"Outcomes.checked", "Outcomes.lookup"}
    check(helpers.isdisjoint(ordinary["native"]) and helpers <= separate["native"].keys()
          and ordinary["counters"]["allocations"] == separate["counters"]["allocations"],
          "inlined and separate outcome producers must keep their allocation behavior")
    checked = separate["native"]["Outcomes.checked"]["entry"]
    lookup = separate["native"]["Outcomes.lookup"]["entry"]
    check(checked["returns"] == ["i64", "i64"] and checked["name"].endswith("_z"),
          "missing payload and tag registers")
    check(lookup["name"].endswith("_n") and lookup["returns"] == ["i64"],
          "missing niche option convention")


def controls(cases):
    def savings(name, control):
        runs = cases[name]["runs"]
        return runs[control]["counters"]["allocations"] - runs["default"]["counters"]["allocations"]

    check(savings("Outcomes", "no-options") == 100000, "unexpected option allocations")
    check(savings("Outcomes", "no-results") == 200000, "unexpected result allocations")
    check(savings("OptionPath", "no-options") == 200000, "generic lookup allocated Some wrappers")
    outcome_controls(cases["Outcomes"]["runs"])
    dispatch_controls(cases["InterfaceDispatch"]["runs"], cases["CapturedDispatch"]["runs"])
    check("fai_run_main_concurrent" in cases["Tasks"]["runs"]["default"]["native"]["$launcher"]["imports"],
          "concurrent launcher was not selected")
    applied_values(cases["FoldPipeline"]["runs"])


NEGATIVE = (
    'public f : Console -> Unit\nlet f c = c.writeLine "x"',
    'public f : Console -> (Unit -> Unit)\nlet f c = fun _ -> c.writeLine "x"',
    'public f : (Unit -> Unit / \'e) -> Unit\nlet f g = g ()',
    'public f : (Unit -> Unit / \'e) -> (Unit -> Unit / \'f) -> Unit / \'e\n'
    'let f a b = const (a ()) (b ())',
    'interface Plain =\n  write : String -> Unit\n'
    'let f = { Plain with write s = stdConsole.writeLine s }',
    'interface I =\n  foo : Int -> Int\nlet f = { I with bar x = x }',
    'let f = { Option with value x = x }',
    'foreign "abs" bad : Int -> Int',
    'foreign "abs" bad : Int -> Int / { Unknown }',
    'foreign "items" bad : List Int -> Int / { Console }',
    'example: 123',
    'forall x: x + 1',
    'forall f: f ()',
    'forall x x: x = x',
    'example: stdConsole.writeLine "x" = ()',
    'let f s = Test.manifest s',
)


def errors(diagnostics):
    return sorted((d["code"], [d["primary"]["byteStart"], d["primary"]["byteEnd"]])
                  for d in diagnostics if d["severity"] == "error")


def diagnostics(tools, binary, directory):
    directory.mkdir()
    path = directory / "Bad.fai"
    checked = []
    with scalar.session(tools, directory / "session") as process:
        for body in NEGATIVE:
            text = f"module Bad\n// λ\n{body}\n"
            path.write_text(text, encoding="utf-8")
            rust = subprocess.run([binary, "--no-daemon", "--message-format=json", "check",
                                   "--no-examples", path], capture_output=True, timeout=60)
            check(rust.returncode == 1, f"reference accepted {body!r}: {rust.stdout[:400]}")
            expected = errors(json.loads(rust.stdout)["diagnostics"])
            warm, elapsed = scalar.request(process, "check", [path])
            fresh = scalar.validated(run_json([tools.candidate, "program", "check", tools.sdk, path]))
            scalar.same_revision(warm, fresh)
            actual = sorted((d["code"], d["span"]) for d in warm["diagnostics"])
            check(expected and actual == expected, f"{body}: reference {expected} != Fai {actual}")
            checked.append({"source": text, "errors": actual, "work": warm["work"],
                            "diagnosticNs": elapsed})
    return checked


def contract_comparison(name, reference, actual):
    worker(actual)
    check(reference["schemaVersion"] == 2 and reference["config"] == {
        "seed": 1, "trials": 100, "maxSize": 100,
    } and reference["ok"] == actual["ok"], f"{name}: different contract settings or outcome")
    rows = actual["results"]
    check(reference["total"] == len(reference["events"]) == len(rows) > 0,
          f"{name}: incomplete contract run")
    expected = errors(reference["diagnostics"])
    observed = sorted((row["code"], row["span"]) for row in rows if row["code"])
    check(expected == observed, f"{name}: reference failures {expected} != Fai {observed}")
    for event, result in zip(sorted(reference["events"], key=lambda x: x["ordinal"]), rows):
        check(event["kind"] == result["kind"] and
              (event["status"] == "passed") == (result["status"] == "passed"),
              f"{name}: wrong order or status {event} vs {result}")
        if "counterexample" in event:
            value = event["counterexample"].partition(" = ")[2]
            check(value and result["message"] == value,
                  f"{name}: different shrunk value {result['message']!r} != {value!r}")
    return rows


CONTRACTS = ("Contracts", "Derived", "WorkerFailures", "GeneratorFailures")


def contracts(tools, binary, fixtures, directory):
    directory.mkdir()
    report = {}
    for name in CONTRACTS:
        path = fixtures / f"{name}.fai"
        result = subprocess.run([binary, "--no-daemon", "--message-format=json", "test", "--seed",
                                 "1", "--count", "100", "--max-size", "100", path],
                                capture_output=True, timeout=120)
        status = 1 if name.endswith("Failures") else 0
        check(result.returncode == status, f"{name}: reference runner exit {result.returncode}")
        reference = json.loads(result.stdout)
        actual = tools.worker("test", directory / name, [path])
        report[name] = contract_comparison(name, reference, actual)
    check([r["code"] for r in report["WorkerFailures"]] == ["FAI6001", "FAI6001", "FAI6003", ""],
          "the worker did not recover after a runtime fault")
    check([r["code"] for r in report["GeneratorFailures"]] ==
          ["FAI6001", "FAI6001", "FAI6005", "FAI6006", "FAI6002", ""],
          "missing generator refusal or shrink evidence")
    files = [fixtures / "OpaqueContracts.fai", fixtures / "Secrets.fai"]
    opaque = tools.worker("test", directory / "opaque", files)
    check(opaque["ok"] and len(opaque["results"]) == 3, "opaque generator check failed")
    report["OpaqueContracts"] = opaque["results"]
    named = [fixtures / "Suite.fai", fixtures / "MixedSuite.fai"]
    listed = tools.worker("test", directory / "discover", named, ["--list"])
    check(listed["ok"] and len(listed["results"]) == 6
          and all(r["status"] == "listed" and not r["stdout"] for r in listed["results"]),
          "discovery ran a test or omitted a leaf")
    original = tools.worker("test", directory / "full", named, ["--list"], mode="full-discovery")
    check(original["ok"] and original["results"] == listed["results"]
          and original["compilation"]["warnings"] == listed["compilation"]["warnings"],
          "compact discovery changed a source location, a warning or a leaf")
    projected, complete = listed["discoveryUnits"], original["discoveryUnits"]
    check(projected.keys() == complete.keys() == {"MixedSuite.tests", "Suite.tests"}
          and 0 < projected["MixedSuite.tests"] < complete["MixedSuite.tests"]
          and projected["Suite.tests"] == complete["Suite.tests"],
          "expected only the literal cases to lose callback dependencies")
    report["discoveryUnits"] = {"default": projected, "full-discovery": complete}
    run = tools.worker("test", directory / "execute", named)
    cases = {r["name"]: r for r in run["results"]}
    check(not run["ok"] and cases.keys() == {"pure", "console", "assertion", "a λ:\ncase",
                                              "ignored", "identity"}
          and cases["console"]["stdout"] == "case output λ\nFAI-TEST:4"
          and cases["ignored"]["status"] == "skipped"
          and cases["assertion"]["code"] == "FAI6009"
          and "expected: 1\nactual: 2" in cases["assertion"]["message"]
          and sum(r["status"] == "passed" for r in run["results"]) == 4,
          f"named test isolation or reporting failed: {cases}")
    report["named"] = run["results"]
    report["discovery"] = discovery(tools, directory / "discovery")
    return report


def discovery(tools, directory):
    """Compare fresh and warm manifests with ordinary suite evaluation in a child."""
    directory.mkdir()
    path = directory / "Names.fai"
    header = "module Names\n// λ\n"
    body = "let body _ =\n  let _ = Expect.fail \"unused\"\n  Test.pass\n"
    signature = "tests : Test.Suite Test.Context { }\nlet tests = "
    group = ('Test.describe "π" [Test.focus (Test.test "first" body),'
             ' Test.skip "later" (Test.test "second" (fun _ -> Test.pass))]\n')
    literal = header + body + signature + group
    initializer = header + 'let body =\n  let _ = 1 / 0\n  fun _ -> Test.pass\n' + signature + group
    replies = {}
    with scalar.session(tools, directory / "warm") as process:
        for label, source, options in (
                ("literal", literal, []), ("same", literal, []),
                ("focused", literal, ["--deny-focused"]),
                ("renamed", literal.replace('"first"', '"new λ"'), []),
                ("duplicate", literal.replace('"second"', '"first"'), []),
                ("initializer", initializer, []), ("repair", literal, [])):
            path.write_text(source, encoding="utf-8")
            args = ["--list", *options]
            warm = worker(scalar.exchange(process, "test", [*args, path])[0])
            full = tools.worker("test", directory / label, [path], args, mode="full-discovery")
            check(warm["ok"] == full["ok"] and warm["results"] == full["results"]
                  and warm["compilation"]["warnings"] == full["compilation"]["warnings"],
                  f"{label}: discovery differs from ordinary evaluation")
            check(warm["ok"] == (label in {"literal", "same", "renamed", "repair"}),
                  f"{label}: unexpectedly accepted or rejected suite")
            if label == "same":
                check(warm["compilation"]["work"]["executions"] == 0,
                      "repeated listing recomputed compiler queries")
            if label == "literal":
                check([row["code"] for row in warm["compilation"]["warnings"]] == ["FAI6011"],
                      "listing lost the discarded check in the deferred body")
            if label == "initializer":
                check(any(row["code"] == "FAI6008" and "division by zero" in row["message"]
                          for row in warm["results"]), "a function-valued initializer was not forced")
                check(warm["discoveryUnits"] == full["discoveryUnits"], "unexpected initializer projection")
            replies[label] = warm["results"]
    check(replies["literal"] == replies["same"] == replies["repair"] != replies["renamed"],
          "wrong manifest after rename or repair")
    return replies


def started_session(process, files):
    result, _ = scalar.exchange(process, "begin-check", files)
    check(result["ok"] and result["paused"], "expected a suspended cold diagnostic read")
    return result["startedRevision"]


def semantic(row):
    return {k: row[k] for k in ("ok", "diagnostics", "signatures", "locals")}


def edits(tools, directory):
    """Every measured request has a fresh-database control with the same input."""
    directory.mkdir()
    source = directory / "Hot.fai"
    files = [source]
    original = "module Hot\nlet bump n = n + 1\nexample: bump 41 = 42\nforall n: bump n = n + 1\n"
    failing = original.replace("n + 1", "n + 2", 1)
    invalid = original.replace("n + 1", "unknown n", 1)
    rows = {}
    with scalar.session(tools, directory / "active") as process:
        source.write_text(invalid)
        revision = started_session(process, files)
        source.write_text(original)
        completed, _ = scalar.exchange(process, "finish-check", files)
        check(completed["ok"] and completed["startedRevision"] == revision < completed["revision"]
              and completed["retries"] == 1, "an obsolete diagnostic snapshot was published")
        fresh = run_json([tools.candidate, "program", "check", tools.sdk, source])
        check(semantic(completed["compilation"]) == semantic(fresh), "retry differed from fresh check")
        rows["retry"] = {"before": revision, "after": completed["revision"],
                         "retries": completed["retries"]}
        for name, text in [("initial", original), ("warm", original), ("body", failing),
                           ("error", invalid), ("moved", "// π\n" + invalid), ("repair", original)]:
            source.write_text(text, encoding="utf-8")
            warm, elapsed = scalar.exchange(process, "test", files)
            worker(warm)
            start = time.perf_counter_ns()
            cold = tools.worker("test", directory / name, files)
            cold_ns = time.perf_counter_ns() - start
            current = warm["compilation"]
            check(semantic(current) == semantic(cold["compilation"]) and
                  warm["results"] == cold["results"] and warm["ok"] == cold["ok"],
                  f"{name}: clean and incremental test differ")
            rows[name] = {"source": text, "ok": warm["ok"], "results": warm["results"],
                          "diagnostics": current["diagnostics"], "work": current["work"],
                          "testNs": elapsed, "coldTestNs": cold_ns}
        check(rows["initial"]["ok"] and rows["warm"]["work"]["executions"] == 0,
              "unchanged tests recomputed compiler queries")
        check([r["code"] for r in rows["body"]["results"]] == ["FAI6001", "FAI6001"]
              and not any("harness" in e for e in rows["body"]["work"]["events"]),
              "a body edit lost its tests or regenerated an unchanged harness")
        check(rows["error"]["diagnostics"] and not rows["error"]["results"] and
              rows["moved"]["work"]["inference"] == 0 and
              rows["error"]["diagnostics"][0]["span"] != rows["moved"]["diagnostics"][0]["span"],
              "source movement lost diagnostic position independence")
        check(rows["repair"]["ok"] and rows["repair"]["results"] == rows["initial"]["results"],
              "test recovery diverged")
        source.write_text("module Hot\nlet spin n = spin (n + 1)\nexample: spin 0 = 0\n")
        timed_out, _ = scalar.exchange(process, "test", ["--timeout-ms", "1000", *files])
        worker(timed_out)
        check(not timed_out["ok"] and len(timed_out["results"]) == 1 and
              timed_out["results"][0]["code"] == "FAI6003" and
              re.search("timeout|timed out|deadline", timed_out["results"][0]["message"], re.I),
              f"unbounded contract did not time out: {timed_out.get('results')}")
        rows["timeout"] = timed_out["results"]
        source.write_text(original)
        resumed, _ = scalar.exchange(process, "test", ["--examples", *files])
        check(worker(resumed)["ok"] and len(resumed["results"]) == 1, "session lost after timeout")
        scalar.exchange(process, "begin-check", files)
        cancelled, _ = scalar.exchange(process, "cancel", [])
        absent, _ = scalar.exchange(process, "finish-check", files)
        check(cancelled["cancelled"] and "error" in absent, "explicit cancellation was ignored")
    return rows


def self_compile(tools, oracle, root, directory):
    files = compiler_files(root)
    row, measurements = build(tools, directory, files)
    expected = set(row["signatures"])
    paths = {path.stem for path in files}
    checked = {name.partition(".")[0] for name in expected}
    check(paths <= checked, f"missing checked modules: {sorted(paths - checked)}")
    ownership = audit(tools, oracle, files, expected)
    objects = set(measurements["objects"])
    check({"Main.main", "Main.runtime", "$launcher"} <= objects and
          objects - {"$launcher"} <= expected | set(ownership["generated"]),
          "compiler executable includes unexplained or missing definitions")
    result = run_json([row["program"], "identify"])
    check(result == {"schemaVersion": 1, "compiler": "fai-boot"}, "self-built entry did not run")
    return {**measurements, "checked": len(expected), "ownership": ownership,
            "executable": compiler.file_digest(Path(row["program"])),
            "sources": {str(p.relative_to(root)): compiler.file_digest(p) for p in files}}


def run(root, out, candidate, adapter, sdk, metadata, linker, binary, oracle):
    data.validate_layout(json.loads((sdk / "runtime-abi.json").read_bytes()))
    reference = run_json([binary, "build-info"])
    source_id = metadata["compiler"]["sourceId"]
    check(reference["sourceId"] == source_id, "service checks require the current reference compiler")
    identity, digest = native.tool_identity(candidate, adapter, sdk)
    tools = Tools(candidate, adapter, sdk, digest, linker["path"], tuple(metadata["nativeFlags"]))
    sources = root / "bootstrap/fixtures/services"
    selected = set(PROGRAMS) - {"InterfaceDispatch", "OptionPath", "FibMemo", "FoldPipeline"}
    fixtures = selected | set(CONTRACTS) | {"OpaqueContracts", "Secrets", "Suite", "MixedSuite"}
    check(fixtures == {p.stem for p in sources.glob("*.fai")}, "missing or untested service fixture")
    types = semantics(tools, oracle, sources, source_id)
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        directory = Path(tmp)
        negative = diagnostics(tools, binary, directory / "diagnostics")
        callbacks = effects.run(tools, binary, root, directory / "callbacks")
        branches = equations.run(tools, binary, directory / "equations")
        tests = contracts(tools, binary, sources, directory / "tests")
        revisions = edits(tools, directory / "edits")
        cases = {name: program(tools, binary, root, directory / name, name) for name in PROGRAMS}
        controls(cases)
        rebuilt = self_compile(tools, oracle, root, directory / "self")
    return {"schemaVersion": 1, "tools": identity, "identity": digest, "reference": reference,
            "linker": linker, "semantics": types, "negative": negative, "callbacks": callbacks, "tests": tests,
            "equations": branches, "edits": revisions, "cases": cases, "compiler": rebuilt}
