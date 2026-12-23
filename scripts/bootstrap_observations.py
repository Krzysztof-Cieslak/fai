"""Compare independent observations on individual Rust compiler test inputs."""

from collections import Counter
import hashlib
import json
import re
import subprocess

from bootstrap_native import check, run_json
import bootstrap_expression
import bootstrap_ownership
from bootstrap_rebuild import canonical, digest, validate_view


FRONT = {"scheme", "local", "locals", "kinds", "effects", "groups", "types", "resolve", "generatedCheck",
         "diagnostics", "check", "span", "redundancy", "fixture", "visibility", "header",
         "exports", "recursive", "contracts", "typeErrors", "rejection", "invalidCore", "environment", "contractLower"}
PLACEMENTS = {"closureAccess", "closureAccessCount"}
LOOP_ANALYSES = {"loopLayout", "callbackArity"}
STORAGE = {"consumingSlice", "invariantLoan", "builderLength", "stackCallback", "hashUpdate", "hashProbe",
           "escapeArity", "choiceAccess", "retainedCallee"} | PLACEMENTS | LOOP_ANALYSES
BACK = STORAGE | {"ownership", "borrow", "reuse", "update", "loop", "lower", "rc", "instructions", "emittedObject",
        "objectKey", "optionLayout",
        "ownerOp", "ownerOpCount", "ownerOpOrder",
        "expression", "resolvedCalls", "optionWire", "slotAccess", "ownershipGraph", "tailGraph", "wholeProgram",
        "cellAccess", "cellAccessCount", "boxedControl", "sequenceAccess", "sequenceAccessCount", "chunkFold",
        "callerAccess", "loopAccess", "floatAccumulator", "peel", "variants", "iterations", "pairedIterations",
        "constructorAccess", "resultAccess", "retainedResult", "affine", "arrayLoop", "stringLoop", "dyingFields",
        "lowerDiagnostics", "foreignArity", "foreignTypes", "localClosure", "functionValue",
        "ordinaryCall", "recordOffset", "intrinsic", "forcingOrder", "nonWrapper",
        "abi", "valueBridge", "fusion", "literal", "tags", "fixedPoint", "parameter", "permutation", "terms",
        "reuseSignature", "reuseEntry", "forwards", "helper", "wrapper", "references", "reduced",
        "primitive", "permuted", "foreign", "sequence", "application", "total", "escape",
        "bounds", "storage", "entryBounds", "resultBounds", "unbounded", "lengths", "unknownEntry",
        "recursiveStorage"}
COUNTERS = {"allocations", "stringCopies", "stringViews", "arrayCopies"}
EXECUTE = COUNTERS | {"execute", "jit", "aot", "boundsTrap"}
QUERIES = COUNTERS | STORAGE | {"scheme", "effects", "check", "types", "local", "locals", "abi", "helper", "application", "total", "borrow",
           "nativeObject", "emittedObject", "format", "generatedCheck", "objectKey", "optionLayout",
           "ownerOp", "ownerOpCount", "ownerOpOrder",
           "escape", "lengths", "reuseSignature", "slotAccess", "cellAccess", "cellAccessCount",
           "boxedControl", "sequenceAccess", "sequenceAccessCount", "callerAccess", "loopAccess", "variants",
           "iterations", "pairedIterations", "constructorAccess", "resultAccess", "retainedResult", "affine",
           "arrayLoop", "stringLoop", "dyingFields", "lowerDiagnostics", "foreignArity", "contractLower"}


class Difference(Exception):
    """A reproducible difference, distinct from a broken verifier or an absent tool."""

    def __init__(self, observation, expected, actual):
        self.observation = observation
        self.expected = expected
        self.actual = actual
        super().__init__(f"{observation}: expected {expected!r}, observed {actual!r}")


def same(kind, expected, actual):
    if canonical(expected) != canonical(actual):
        raise Difference(kind, expected, actual)


def diagnostics(row, focus):
    return [(severity, d["code"], *d["span"], d["message"])
            for severity, field in (("error", "diagnostics"), ("warning", "warnings"))
            for d in row[field] if d["path"] == str(focus)]


def binding(row, name):
    key = row.get("module", "") + "." + name
    if key not in row["bindings"]:
        raise Difference("binding", key, [d["code"] for d in row["diagnostics"]])
    return row["bindings"][key]


def local(row, definition, name):
    for key, ty in binding(row, definition)["locals"]:
        if key == name:
            return ty
    raise Difference("local", [definition, name], None)


def variables(environment):
    """One alpha-renaming for the full map; never rename each local independently."""
    seen = {}
    def variable(match):
        return "'" + str(seen.setdefault(match[0], len(seen)))
    return {key: re.sub(r"'[a-z][0-9]*", variable, value)
            for key, value in sorted(environment.items())}


def solved(types):
    """One bijective variable numbering per vector. Keep nominal names and row tails."""
    indices = {}

    def visit(item):
        if item[0] == "parameter":
            _, key = item
            return ["parameter", indices.setdefault(canonical(key), len(indices))]
        check(item[0] == "apply", f"unresolved or invalid type {item!r}")
        _, head, args = item
        return ["apply", head, [visit(arg) for arg in args]]

    return [visit(ty) for ty in types]


def fixture_types(row, expected):
    # The reference body query and the top-level type query number their
    # variables independently. Keep all occurrences of repeated local names.
    prefix = row["module"] + "."
    names = sorted(key.removeprefix(prefix) for key in row["bindings"]
                   if key.startswith(prefix) and "$" not in key)
    same("definitions", sorted(expected), names)
    count = sum(environment(row, name, definition) for name, definition in expected.items())
    return {"signatures": len(names), "binders": count}


def environment(row, name, definition):
    actual = binding(row, name)
    same(f"{name}: signature", solved([definition["value"]]), solved([actual["value"]]))
    left = sorted(definition["locals"], key=lambda pair: pair[0])
    right = sorted(((label, ty) for (label, _), ty in
                    zip(actual["locals"], actual["solved"], strict=True)), key=lambda pair: pair[0])
    same(f"{name}: locals", [k for k, _ in left], [k for k, _ in right])
    same(f"{name}: shared types", solved([ty for _, ty in left]), solved([ty for _, ty in right]))
    return len(left)


def annotations(row, issues, expected):
    """The Rust fixture checker parses the assertions, including their default-clean rule."""
    counts = Counter()
    for item in expected:
        if item == "Clean":
            counts["Clean"] += 1
            same("clean", [], [code for severity, code, *_ in issues if severity == "error"])
            continue
        [(kind, value)] = item.items()
        counts[kind] += 1
        if kind == "Type":
            same("type:" + value["name"], value["rendered"], binding(row, value["name"])["type"])
        elif kind == "Local":
            key = value["func"] + "." + value["var"]
            same("local:" + key, value["rendered"], local(row, value["func"], value["var"]))
        elif kind in {"Warn", "Error"}:
            required = "warning" if kind == "Warn" else "error"
            same(kind + ":" + value, True, any((level, code) == (required, value)
                                                for level, code, *_ in issues))
        elif kind == "Count":
            same("count", value["n"], sum(level == value["severity"] for level, *_ in issues))
        else:
            raise ValueError(f"unknown Rust assertion {item}")
    if not counts.keys() & {"Warn", "Error", "Count", "Clean"}:
        same("implicit clean", [], [code for level, code, *_ in issues if level == "error"])
        counts["ImplicitClean"] += 1
    return dict(counts)


def codes(kind, issues):
    """Restrict the driver result to the phase being queried, before comparing it."""
    values = [item[1] for item in issues]
    if kind == "resolve":
        return [code for code in values if code.startswith("FAI2")]
    if kind == "types":
        # Constructor lookup, exposed type names and type visibility can
        # also be diagnosed by type checking itself.
        return [code for code in values if not code.startswith("FAI2")
                or code in {"FAI2012", "FAI2015", "FAI2020"}]
    return values


def generated_check(reference, answer):
    same("generated schemes", reference[0], answer[0])
    same("generated diagnostic codes, severities and ranges", sorted(reference[1]), sorted(answer[1]))


def frontend(case, row, focus):
    name, kind, expected = case["name"], case["kind"], case["expected"]
    issues = diagnostics(row, focus)
    if kind == "generatedCheck":
        generated_check(expected, query_answer(case, row, focus))
        return {kind: 1}
    if kind == "fixture":
        assertions, locations, types = expected
        checks = annotations(row, issues, assertions)
        # Stronger than ERROR annotations: keep the primary range, multiplicity,
        # and severity of every separate diagnostic in the original fixture.
        same("located", sorted(locations), sorted([*d[:4]] for d in issues))
        if types is not None:
            checks.update(fixture_types(row, types))
        return checks
    if kind == "rejection":
        check(expected and not row["ok"] and "batch" not in row, "missing frontend refusal")
        same("located refusal", sorted(expected), sorted(list(d[1:4]) for d in issues if d[0] == "error"))
    elif kind == "environment":
        return {"environment": 1, "localSlots": environment(row, name, expected)}
    elif kind == "scheme":
        same(kind, expected, binding(row, name)["type"])
    elif kind == "local":
        same(kind, expected[1], local(row, name, expected[0]))
    elif kind == "locals":
        entry = binding(row, name)
        actual = {key: ty for (key, _), ty in zip(entry["locals"], entry["shared"], strict=True)}
        same(kind, variables(expected), variables(actual))
    elif kind == "kinds":
        same(kind, expected, row.get("kinds", {}).get(row.get("module", "") + "." + name))
    elif kind == "groups":
        prefix = row.get("module", "") + "."
        same(kind, sorted(sorted(prefix + n for n in group) for group in expected),
             sorted(sorted(group) for group in row.get("groups", [])))
    elif kind == "header":
        same(kind, expected, row.get("headers", {}).get(row.get("module", "") + "." + name))
    elif kind in {"exports", "contracts", "recursive"}:
        prefix = row.get("module", "") + "."
        if "headers" not in row:
            raise Difference("resolution", "resolved module", row["diagnostics"])
        if kind == "exports":
            actual = [key for key, (visibility, _) in row["headers"].items() if visibility == "public"]
        else:
            actual = row[kind]
        same(kind, sorted(prefix + key for key in expected), sorted(actual))
    elif kind == "effects":
        key = row.get("module", "") + "." + name
        rejected = row.get("rejectedEffects", {})
        actual = rejected[key] if key in rejected else binding(row, name)["effects"]
        same(kind, sorted(expected), sorted(actual))
    elif kind == "span":
        found = [list(item[2:4]) for item in issues if item[1] == name]
        same(kind, expected, found[0] if found else None)
    elif kind == "visibility":
        same(kind, sorted(expected), sorted([*item[2:]] for item in issues if item[1] == "FAI2015"))
    elif kind == "redundancy":
        location, other = expected
        same(kind, [] if location is None else [location],
             [list(item[2:]) for item in issues if item[1] == "FAI4002"])
        same("other errors", sorted(other), sorted(list(item[1:4]) for item in issues
                                                   if item[0] == "error" and item[1] != "FAI4002"))
    elif kind in {"types", "resolve", "check"}:
        same(kind, sorted(expected), sorted(codes(kind, issues)))
    elif kind in {"diagnostics", "typeErrors"}:
        # Salsa can accumulate the same diagnostic through several dependency
        # paths. Deduplicate identical reports on the Rust side like its driver.
        same(kind, sorted(set(map(tuple, expected))),
             sorted(d[1:] for d in issues if kind == "diagnostics" or d[0] == "error"))
    else:
        raise ValueError(f"missing frontend comparison: {kind}")
    return {kind: 1}


def lanes(rep):
    count = bootstrap_ownership.owner_width(rep)
    if rep in ("int", "word", "option", "pointerOption"):
        return ["i64"]
    if rep in ("intState", "result"):
        return ["i64", "i64"]
    if rep == "float":
        return ["f64"]
    if isinstance(rep, list) and len(rep) == 2 and rep[0] == "spread" and 1 <= rep[1] <= 8:
        return ["f64"] * rep[1]
    if isinstance(rep, list) and rep[0] in {"fields", "result"}:
        return ["i64"] * (count + int(rep[0] == "result"))
    raise ValueError(f"unknown representation {rep}")


def rust_rep(rep):
    if isinstance(rep, str):
        return {"Uniform": "word", "ScalarInt": "int", "ScalarFloat": "float"}[rep]
    [(kind, fields)] = rep.items()
    if kind == "Niche":
        return {"A": "pointerOption", "B": "option"}[fields]
    if kind == "Spread":
        if fields == ["ScalarInt", "Uniform"]:
            return "intState"
        if fields and set(fields) == {"ScalarFloat"}:
            return ["spread", len(fields)]
        if fields == ["Uniform", "Uniform"]:
            return ["fields", 2]
        raise ValueError(f"unknown Rust spread shape {fields}")
    if kind == "TaggedResult":
        return "result" if fields == [0, 0] else ["result", *fields]
    raise ValueError(f"unknown Rust representation {rep}")


def query_rep(rep):
    """Encode a Fai layout for the Rust source-ABI tests that accept it."""
    if rep == "result":
        return {"TaggedResult": [0, 0]}
    if isinstance(rep, str):
        return {"word": "Uniform", "int": "ScalarInt", "float": "ScalarFloat"}[rep]
    if rep == ["fields", 2]:
        return {"Spread": ["Uniform", "Uniform"]}
    if len(rep) == 3 and rep[0] == "result":
        return {"TaggedResult": rep[1:]}
    raise ValueError(f"unexpected query representation {rep}")


def query_answer(case, row, focus=None):
    """Project only the measured value. The expected value is not an input to the compiler."""
    kind, name = case["kind"], case["name"]
    if kind in PLACEMENTS:
        return closure_access(case, row["definition"]["entry"])
    if kind in {"choiceAccess", "retainedCallee"}:
        return reduced_access(case, row["definition"])
    if kind in STORAGE:
        return storage_answer(kind, row)
    if kind == "generatedCheck":
        prefix = row["module"] + "."
        definitions = {key.removeprefix(prefix): value["type"] for key, value in row["bindings"].items()
                       if key.startswith(prefix)}
        for key, ty in row.get("rejectedSignatures", {}).items():
            check(not row["ok"] and key.startswith(prefix) and key not in row["bindings"]
                  and row["headers"][key][1] is True, "unverified signature of a rejected definition")
            definitions[key.removeprefix(prefix)] = ty
        issues = [[code, severity == "error", start, end]
                  for severity, code, start, end, _ in diagnostics(row, focus)]
        return [definitions, issues]
    if kind == "scheme":
        return binding(row, name)["type"]
    if kind == "local":
        variable = case["expected"][0]
        return [variable, local(row, name, variable)]
    if kind == "locals":
        entry = binding(row, name)
        return {key: ty for (key, _), ty in zip(entry["locals"], entry["shared"], strict=True)}
    if kind in ("types", "check"):
        return codes(kind, diagnostics(row, focus))
    if kind == "effects":
        key = row.get("module", "") + "." + name
        rejected = row.get("rejectedEffects", {})
        return sorted(rejected[key] if key in rejected else binding(row, name)["effects"])
    if kind == "helper":
        return row["helper"]
    if kind == "lowerDiagnostics":
        return [item["code"] for item in row["diagnostics"]]
    if kind == "foreignArity":
        return len(row["definition"]["entry"]["parameters"])
    if kind == "variants":
        return len(row["generated"])
    if kind in {"iterations", "pairedIterations"}:
        return iteration_workers(row, kind == "pairedIterations")
    if kind in {"constructorAccess", "resultAccess"}:
        needle, _ = case["expected"]
        return [needle, constructor_access(row, needle)]
    if kind == "affine":
        return sorted(item["sum"] for item in row["affine"])
    if kind == "dyingFields":
        return dying_fields(row)
    if kind in {"arrayLoop", "stringLoop"}:
        selected = row["buffer"]
        if selected is None:
            return False if kind == "arrayLoop" else None
        same("buffer specialization", kind, selected["kind"] + "Loop")
        return True if kind == "arrayLoop" else selected["recheck"]
    if kind == "application":
        count = case["expected"][0]
        return [count, row["total"][count]]
    if kind == "total":
        return row["total"][row["typed"]["source"]["signature"][0]]
    if kind == "escape":
        return [use != "inspected" for use in row["escape"]]
    if kind == "lengths":
        return sorted(row["lengths"])
    if kind == "slotAccess":
        needle, _ = case["expected"]
        return [needle, slot_access(row["definition"], needle)]
    if kind in {"ownerOp", "ownerOpCount", "ownerOpOrder"}:
        return owner_predicate(kind, case["expected"][:-1], row["definition"])
    if kind in {"cellAccess", "cellAccessCount", "boxedControl"}:
        needle, _ = case["expected"]
        n = cell_access(row["definition"]["entry"], needle)
        return [needle, n if kind == "cellAccessCount" else n > 0]
    if kind in {"sequenceAccess", "sequenceAccessCount"}:
        needle, _ = case["expected"]
        n = sequence_access(row, needle)
        return [needle, n if kind == "sequenceAccessCount" else n > 0]
    if kind in {"loopAccess", "callerAccess"}:
        needle, _ = case["expected"]
        return [needle, pipeline_access(row, needle, kind == "loopAccess")]
    shape = row["definition"]["entry"]["signature"]
    if kind == "borrow":
        return shape["borrowed"]
    if kind == "reuseSignature":
        return [] if shape["reuse"] is None else [shape["reuse"]]
    if kind == "abi":
        return {"params": list(map(query_rep, shape["arguments"])), "ret": query_rep(shape["result"]),
                "register_abi": bool(shape["arguments"])}
    raise ValueError(f"no replay projection for {kind}")


def verify_signature(name, shape, batch):
    """Reconstruct the native entry independently of the candidate's ABI encoder."""
    prefix = "ff_" + hashlib.sha256(name.encode()).hexdigest() + "_"
    entries = [f for f in batch["functions"] if f["signature"]["name"].startswith(prefix)]
    direct = [entry for entry in entries if entry["export"]]
    same("native entry count", 1, len(direct))
    signature = direct[0]["signature"]
    args = ["i64"] if shape["reuse"] is not None else []
    for rep, loan in zip(shape["arguments"], shape["borrowed"], strict=True):
        if not (loan and rep == "int"):
            args.extend(lanes(rep))
    same("native parameters", args, signature["params"])
    same("native result", lanes(shape["result"]), signature["returns"])
    target = batch["target"]
    limit = 8 if target.startswith("aarch64-") else 1 if target == "x86_64-pc-windows-msvc" else 2
    private = len(signature["returns"]) > limit
    same("private register convention", private, signature.get("tail", False))
    for entry in entries:
        if entry["signature"]["name"] == prefix + "value":
            same("uniform parameter slots", ["i64", "i64"], entry["signature"]["params"])
            same("uniform result slot", ["i64"], entry["signature"]["returns"])


def verify_ownership(name, owned, audit, oracle):
    """Require an independent interpretation of every block, including lifted functions."""
    functions = [owned["entry"], *(fn for _, fn in owned["lambdas"])]
    calls = {tuple(key): value for key, value in owned["calls"]}
    same("owned name", name, ".".join(owned["id"]))
    same("owned functions", [fn["id"] for fn in functions], [fn["id"] for fn in audit])
    count = 0
    for fn, program in zip(functions, audit, strict=True):
        same("borrow mask", fn["signature"]["borrowed"], program["borrowed"])
        blocks = fn["blocks"]
        check(blocks, f"{name}: empty function")
        same("owned blocks", [b["label"] for b in blocks], [b["id"] for b in program["blocks"]])
        for block, projected in zip(blocks, program["blocks"], strict=True):
            same("ownership steps", [s[0] for s in block["steps"]],
                 [next(iter(s)) for s in projected["steps"]])
            same("control paths", 2 if block["exit"][0] == "branch" else 1,
                 len(projected["paths"]))
            count += 1
        same("ownership projection", bootstrap_ownership.project(fn, calls), program)
    result = run_json([oracle, "verify-blocks"],
                      input=canonical({"schemaVersion": 1, "definitions": {name: audit}}))
    same("verified blocks", {"schemaVersion": 1, "blocks": count}, result)
    return count


def generated_calls(name, row):
    """Check every call into a generated entry, including edges between variants."""
    generated = row["generated"]
    pending = [name]
    reached = set()
    while pending:
        caller = pending.pop()
        source = row if caller == name else generated[caller]
        for key, shape in source["definition"]["calls"]:
            callee = ".".join(key)
            if not callee.startswith(name + "$loop$"):
                continue
            same("missing generated entry", True, callee in generated)
            same("generated call convention", shape, generated[callee]["definition"]["entry"]["signature"])
            if callee not in reached:
                reached.add(callee)
                pending.append(callee)
    same("generated loops", sorted(reached), sorted(generated))


def verify_native(name, row, tools, oracle, directory, *, inspect=False):
    """Verify the actual machine instructions and ask Cranelift to compile them."""
    typed = row["typed"]
    same("typed name", name, ".".join(typed["id"]))
    check(typed["root"] in dict(typed["nodes"]), "missing root of typed definition")
    validate_view(name, typed["source"])
    if typed["physical"] != "same":
        validate_view(name, typed["physical"])
    view = typed["source"] if typed["physical"] == "same" else typed["physical"]
    bootstrap_ownership.check_parameters(view, row["definition"]["entry"])
    same("unresolved targets", [], [key for key, target in typed["source"]["targets"]
                                      if target[0] == "missing"])
    result = compiled(name, row, tools, oracle, directory, inspect=inspect)
    generated = row["generated"]
    generated_calls(name, row)
    private = bootstrap_ownership.exclusive_calls(row["definition"]["entry"])
    related = {}
    for symbol, child in generated.items():
        if bootstrap_ownership.slot_operations(child["definition"]["entry"]):
            same("private array source", True, symbol in private)
        related[symbol] = compiled(symbol, child, tools, oracle, directory)
        result["blocks"] += related[symbol]["blocks"]
    return {**result, "typed": digest(typed), "generated": related}


def instruction_bytes(row):
    """Round-trip the producer's byte sequence, including its field and instruction order."""
    encoded = json.dumps(row["batch"], ensure_ascii=False, allow_nan=False,
                         separators=(",", ":")).encode()
    same("instruction transport", row["batchDigest"], hashlib.sha256(encoded).hexdigest())
    return encoded


def worker_digest(row):
    """The cached JIT unit must be identical apart from its relocation setting."""
    batch = row["batch"]
    same("native relocation setting", True, batch["settings"]["pic"])
    unit = {**batch, "settings": {**batch["settings"], "pic": False}}
    raw = json.dumps(unit, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode()
    value = hashlib.sha256(raw).hexdigest()
    same("JIT unit transport", row["workerDigest"], value)
    return value


def compiled(name, row, tools, oracle, directory, *, inspect=False):
    owned, batch = row["definition"], row["batch"]
    blocks = verify_ownership(name, owned, row["audit"], oracle)
    verify_signature(name, owned["entry"]["signature"], batch)
    request, obj = directory / "batch.json", directory / "batch.o"
    request.write_bytes(instruction_bytes(row))
    obj.unlink(missing_ok=True)
    flags = ["--inspect-ir"] if inspect else []
    result = run_json([tools.adapter, *flags, request, obj], stderr=subprocess.PIPE)
    check(result["ok"] and result["version"] == 1 and result["inputBytes"] == request.stat().st_size
          and result["objectBytes"] == obj.stat().st_size > 0 and obj.read_bytes().startswith(b"\x7fELF"),
          f"adapter did not emit an ELF object for {name}")
    evidence = {"blocks": blocks, "owned": digest(owned), "batch": digest(batch), "worker": worker_digest(row),
                "object": hashlib.sha256(obj.read_bytes()).hexdigest()}
    if inspect:
        ir = result["ir"]
        check(batch["functions"][0]["export"] and len(ir) == len(batch["functions"])
              and all(isinstance(body, str) and body.startswith("function ") for body in ir),
              f"{name}: missing entry or lifted Cranelift text")
        evidence["ir"] = ir
    return evidence


def fixed_point(entry):
    """All changed floating lanes must guard rebinding to the final counter."""
    blocks = {b["label"]: b for b in entry["blocks"]}
    types = dict(entry["registers"])
    params = entry["parameters"]
    for block in blocks.values():
        if block["exit"][0] != "branch":
            continue
        _, _, _, ordinary = block["exit"]
        resume = blocks[ordinary]["exit"]
        if resume[0] != "recur":
            continue
        args = resume[1]
        expected = {(a, b) for a, b in zip(params, args, strict=True) if a != b and types[a] == "float"}
        if not expected:
            continue
        seen = set()
        while block["exit"][0] == "branch" and len(seen) < len(expected):
            _, flag, yes, no = block["exit"]
            tests = [tuple(step[4]) for step in block["steps"] if step[0] == "eval"
                     and step[1] == flag and step[3] == ["compare", "="]]
            if no != ordinary or len(tests) != 1 or tests[0] in seen:
                break
            seen.add(tests[0])
            block = blocks[yes]
        if seen == expected and block["exit"][0] == "recur":
            changed = [types[p] for p, a, b in zip(params, args, block["exit"][1], strict=True)
                       if a != b]
            if changed == ["int"]:
                return True
    return False


def instructions(row):
    for component in (row, *row.get("generated", {}).values()):
        owned = component["definition"]
        for fn in (owned["entry"], *(fn for _, fn in owned["lambdas"])):
            for block in fn["blocks"]:
                yield from (step for step in block["steps"] if step[0] == "eval")


def local_closure(case, row):
    """Keep the binder, expression, lifted result and captured value related."""
    name, expected, captured = case["expected"]
    same("local function type", expected, local(row, case["name"], name))
    typed = row["typed"]
    nodes = dict(typed["nodes"])
    _, [([_, (_, slot)], site)], last = nodes[typed["root"]]
    kind, parameters, body = nodes[site]
    same("local function arity", ["lambda", 2], [kind, len(parameters)])
    view = typed["source"]
    types, terms = view["types"], dict(view["terms"])
    same("local function binder", dict(view["locals"])[slot], terms[site])
    value = types[terms[site]]
    first, second = value[2][1], value[2][2]
    same("pure prefix", ["apply", "!", []], first)
    same("saturating effect", ["apply", "!" if captured else "!Console", []], second[2][1])
    same("lifted result", types[terms[body]], second[2][2])
    closures = [s for s in instructions(row) if s[3][0] == "closure"]
    same("lifted function", site, closures[0][3][1])
    if captured:
        same("second closure capture", [["closure", last], [closures[0][1]]], closures[1][3:5])
    else:
        same("returned method", ["local", slot], nodes[last])
        same("returned function type", value, types[terms[last]])


def foreign_entry(case, row):
    [[_, symbol, inputs, output]] = [s[3] for s in instructions(row) if s[3][0] == "foreign"]
    params = [ty[1] for ty in inputs]
    if case["kind"] == "foreignTypes":
        spell = lambda ty: "()" if ty == "Unit" else ty
        same("foreign argument and result types", case["expected"],
             [list(map(spell, params)), spell(output[1])])
    else:
        same("foreign source arity", case["expected"], query_answer(case, row))
    machine = {"Unit": [], "String": ["i64", "i64"], "Bool": ["i64"],
               "Int": ["i64"], "Float": ["f64"]}
    args = [lane for ty in params for lane in machine[ty]]
    result = machine[output[1]][:1]
    if output[1] == "String":
        args.append("i64")
    [native] = [signature for signature in row["batch"]["imports"] if signature["name"] == symbol]
    same("foreign call convention", [args, result], [native["params"], native["returns"]])


def dying_fields(row):
    """Read the actual field offsets transferred at each parent death point."""
    fn, _ = entry_ops(row)
    transfers = []
    for block in fn["blocks"]:
        ops = block["ops"]
        for i, op in enumerate(ops):
            if op.get("call", [None])[0] != "fai_take_fields":
                continue
            [owner] = op["call"][1]
            fields = []
            for prior in reversed(ops[:i]):
                if "load" not in prior or prior["load"][:2] != ["i64", owner]:
                    break
                offset = prior["load"][2]
                check(offset >= 8 and offset % 8 == 0, "invalid compact slot")
                fields.append(offset // 8 - 1)
            transfers.append(fields[::-1])
    same("two complete recursive tree arms", [[0, 1], [0, 1]], transfers)
    return sorted({field for fields in transfers for field in fields})


def buffer_loop(row):
    """Check that only the slow copy checks ownership at individual writes."""
    selected = row["buffer"]
    if selected is None:
        return
    owner = row["definition"]["entry"]
    root = selected["root"]
    check(root in owner["parameters"] and root not in owner["loans"], "not an owned buffer parameter")
    operations = {step[1]: step[3] for step in instructions(row)}
    writes = [operations[i] for i in selected["updates"]]
    check(writes and all(op[0] == "native" and op[1][0] == "set" if selected["kind"] == "array"
                         else op[0] == "intrinsic" and op[1][1] == "fai_string_concat"
                         for op in writes), "missing buffer updates")
    fn, _ = entry_ops(row)
    blocks = fn["blocks"]
    guard = blocks[0]["exit"]["jump"][0]
    same("initial owner test", 1, sum("atomicLoad" in op for op in blocks[guard]["ops"]))
    _, (fast, _), (slow, _) = blocks[guard]["exit"]["branch"]
    check(fast != slow and guard not in {fast, slow}, "missing second loop version")

    def walk(header):
        pending, seen = [header], set()
        checks = 0
        while pending:
            i = pending.pop()
            if i in seen:
                continue
            seen.add(i)
            if i == guard:
                continue
            block = blocks[i]
            checks += sum("atomicLoad" in op for op in block["ops"])
            exit = block["exit"]
            if "jump" in exit:
                pending.append(exit["jump"][0])
            elif "branch" in exit:
                pending.extend(target for target, _ in exit["branch"][1:])
        return seen, checks

    direct, fast_checks = walk(fast)
    ordinary, slow_checks = walk(slow)
    same("private loop count tests", 0, fast_checks)
    same("per-write fallback", True, slow_checks > 0)
    same("startup recheck", selected["recheck"], guard in ordinary)
    check(direct.isdisjoint(ordinary) and guard not in direct, "versions shared a mutable path")


def affine(row):
    """Identify the wrapping differences in SSA and check the actual native induction slots."""
    entry = row["definition"]["entry"]
    fn, ops = entry_ops(row)
    start = fn["blocks"][0]
    bindings = {step[1]: step for step in instructions({"definition": row["definition"]})}
    derived = row["affine"]
    check(len(derived) <= 4, "too many affine counters")
    # The scan fixtures have a fixed Int, a counter Int and a list.
    # Every counter must be part of the actual entry-to-header jump.
    fixed, counter, _ = entry["parameters"]
    label, args = start["exit"]["jump"]
    same("affine header width", len(entry["parameters"]) + len(derived),
         len(fn["blocks"][label]["params"]))
    for index, item in enumerate(derived):
        direction = item["sum"]
        same("affine parameter identities", [fixed, counter], [item["fixed"], item["counter"]])
        delta = 1 if direction else -1
        same("affine transition", delta, item["step"])
        difference = bindings[item["difference"]]
        operands = [item["operand"], fixed]
        same("wrapping subtraction", [["arithmetic", "-"], operands if direction else operands[::-1]],
             difference[3:5])
        comparison = bindings[item["test"]]
        same("equality-only use", [["compare", "="], [item["difference"], counter]], comparison[3:5])
        register = args[index] - len(start["params"])
        check(0 <= register < len(start["ops"]), "missing native affine limit")
        same("initial affine limit", {"bin": ["add" if direction else "sub", 0, 1]},
             start["ops"][register])
        same("updated affine limit", True,
             any(op.get("imm", [None])[0] == "add" and op["imm"][-1] == delta for op in ops))


def constructor_access(row, needle):
    """Read a constructor or a call from the ordered operations at the matching boundary."""
    ops = [step[3] for step in instructions({"definition": row["definition"]})]
    if needle == "@step":
        return ["call", [row["module"], "step"]] in ops
    if needle == '"step"':
        return ["text", "step"] in ops
    if needle == "(/ ":
        return ["arithmetic", "/"] in ops
    if needle == "<=":
        return ["compare", "<="] in ops
    return any(op[0] == {"(data ": "make", "(field ": "field", "(tag": "tag"}[needle] for op in ops)


def iteration_workers(row, paired):
    """Recover iteration and traversal roles from edges and representations."""
    generated = row["generated"]
    for owner in generated.values():
        definition = owner["definition"]
        if definition["entry"]["signature"]["result"] != "word":
            continue
        targets = {tuple(s[3][1]) for s in instructions(owner) if s[3][0] == "call"}
        for key, shape in definition["calls"]:
            child = generated.get(".".join(key))
            if not child or tuple(key) not in targets:
                continue
            fn = child["definition"]["entry"]
            inputs = fn["signature"]["arguments"]
            if len(inputs) != (4 if paired else 3) or inputs[:2] != ["int", "int"]:
                continue
            if "word" in inputs or not any(b["exit"][0] == "recur" for b in fn["blocks"]):
                continue
            if paired:
                spread = inputs[2] == inputs[3] == ["spread", 2]
                return [shape == fn["signature"] and shape["result"] == ["spread", 4], spread]
            return inputs[2] == fn["signature"]["result"]
    return [False, False] if paired else False


def peeling(case, row, control):
    """Count instructions and exits in the two candidates, not Rust's expression nodes."""
    changed, original_size, result_size = case["expected"]
    before, after = (r["definition"]["entry"] for r in (control, row))
    same("recursion ABI", before["signature"], after["signature"])
    same("scalar expansion", changed, before["blocks"] != after["blocks"])
    cost = lambda fn: sum(1 + len(block["steps"]) for block in fn["blocks"])
    base, current = cost(before), cost(after)
    if changed:
        same("bounded expansion", True, base < current <= base + 224)
        if result_size > original_size * 4:
            same("multiple branching layers", True, current > base * 4)
        target = row["definition"]["id"]
        same("residual recursion", True, any(s[3] == ["call", target] for s in instructions(row)))
    return [base, current]


def pipeline_access(row, needle, generated):
    if generated:
        same("generated callback loops", 1, len(row["generated"]))
        row = next(iter(row["generated"].values()))
    definition = row["definition"]
    steps = list(instructions({"definition": definition}))
    ops = [s[3] for s in steps]
    if needle.startswith("@fuse#"):
        # The Rust names use consecutive ordinals; Fai uses source sites.
        # Check the requested number of distinct, called loops of this owner.
        scope, owner = definition["id"]
        symbols = {".".join(op[1]) for op in ops if op[0] == "call" and op[1][0] == scope
                   and op[1][1].startswith(owner + "$loop$")}
        same("generated dependencies", sorted(row["generated"]), sorted(symbols))
        if needle == "@fuse#":
            return bool(symbols)
        _, expected_owner, ordinal = needle.split("#")
        same("generated owner", expected_owner, owner)
        return 0 <= int(ordinal) < len(symbols)
    if needle.startswith("@"):
        return any(op[0] in {"call", "global"} and op[1][1] == needle[1:] for op in ops)
    if needle == "(/ 1 0)":
        constants = {s[1]: s[3][1] for s in steps if s[3][0] == "literal"}
        return any(s[3] == ["arithmetic", "/"] and [constants.get(i) for i in s[4]] == [1, 0]
                   for s in steps)
    if needle == "(+ ":
        return ["arithmetic", "+"] in ops
    if needle == "closure":
        return any(op[0] == "closure" for op in ops)
    codes = {"arrayWithCapacity": {"reserve"}, "arrayUnique": {"unique"}, "arrayTake": {"takeSlot"},
             "arrayPut": {"putSlot"}, "arrayGet": {"get"}, "arrayPush": {"push", "pushReserved", "pushImmediate"},
             "arrayPushReserved": {"pushReserved"}, "arrayRepeat": {"repeat", "repeatLeaf"},
             "stringLength": {"textLength"}}
    check(needle in codes, f"unsupported pipeline assertion: {needle!r}")
    return any(op[0] == "native" and op[1][0] in codes[needle] for op in ops)


def sequence_access(row, needle):
    ops = [step[3] for step in instructions({"definition": row["definition"]})]
    if needle == "listReversePrefix":
        return sum(op[0] == "intrinsic" and op[1][:2] == ["primitive", "fai_list_reverse_prefix"]
                   for op in ops)
    if needle == "(data ":
        return sum(op[0] == "make" for op in ops)
    check(needle in {"@items", "@foldl", "@neighbors", "@bump", "@concat"},
          f"unsupported sequence operation: {needle!r}")
    return sum(op[0] in {"call", "global"} and op[1][1] == needle[1:] for op in ops)


def slot_access(definition, needle):
    check(needle in {"arrayGet", "arrayPeek", "dataPeek", "(field 0", "(field 1"},
          f"unsupported projection observation {needle!r}")
    for fn in (definition["entry"], *(child for _, child in definition["lambdas"])):
        borrowed = set(dict(fn["peeks"])) | set(fn["cursors"])
        for block in fn["blocks"]:
            for step in block["steps"]:
                if step[0] != "eval":
                    continue
                reg, op = step[1], step[3]
                if op[0] == "native" and op[1][0] == "get":
                    access = "arrayPeek" if reg in borrowed else "arrayGet"
                elif op[0] == "field":
                    access = "dataPeek" if reg in borrowed else f"(field {op[1]}"
                else:
                    continue
                if access == needle:
                    return True
    return False


def callback_count(entry, parameter):
    """Maximum callback applications on one path, stopping at the next loop iteration."""
    blocks = {b["label"]: b for b in entry["blocks"]}
    check(len(blocks) == len(entry["blocks"]), "duplicate update block")
    counts = {}
    active = set()

    def visit(label):
        check(label not in active, "unexpected internal cycle in update operation")
        if label in counts:
            return counts[label]
        active.add(label)
        block = blocks[label]
        calls = sum(s[0] == "eval" and s[3] == ["apply"] and s[4][0] == parameter for s in block["steps"])
        exit = block["exit"]
        if exit[0] == "branch":
            calls += max(visit(exit[2]), visit(exit[3]))
        elif exit[0] == "jump":
            calls += visit(exit[1])
        else:
            check(exit[0] in {"return", "recur", "trap"}, "unexpected update terminator")
        active.remove(label)
        counts[label] = calls
        return calls

    value = visit(0)
    same("reachable update blocks", len(blocks), len(counts))
    return value


def storage_query(case):
    return case["kind"] in STORAGE or (case["kind"] == "borrow" and
                                      case.get("origin", "").startswith("crates/fai-tests/tests/"))


def reduced_access(case, definition):
    """Inspect the actual receiver projections, calls and materialized cells after reduction."""
    entry = definition["entry"]
    steps = [s for b in entry["blocks"] for s in b["steps"] if s[0] == "eval"]
    ops = [s[3] for s in steps]
    targets = [op[1] for op in ops if op[0] in {"call", "global"}]
    if case["kind"] == "retainedCallee":
        module, name, _ = case["expected"]
        return [module, name, [module, name] in targets]
    needle, _ = case["expected"]
    if needle in {"@pick", "@action", "@fail", "@>>"}:
        found = [definition["id"][0], needle[1:]] in targets
    elif needle == "(field ":
        # A scalar-replaced one-slot receiver keeps an explicit `part`
        # projection on the way to the indirect call.
        called = {s[4][0] for s in steps if s[3] == ["apply"]}
        projections = [s[1] for s in steps if s[3][0] in {"field", "part"}]
        check(not projections or called.intersection(projections), "projection is unrelated to receiver dispatch")
        found = bool(projections)
    elif needle == "(data ":
        found = any(op[0] in {"make", "pack"} for op in ops)
    elif needle == "closure":
        found = any(op[0] == "closure" for op in ops)
    elif needle == '"once"':
        found = ["text", "once"] in ops
    else:
        raise ValueError(f"unrecognized reduction predicate {needle!r}")
    return [needle, found]


def closure_access(case, entry):
    """Distinguish a captured lambda from a partially applied global."""
    needle, _ = case["expected"]
    check(needle in {"closure/heap", "closure/stack", "(app @add", "app stack"}, "unexpected placement query")
    steps = {s[1]: s for block in entry["blocks"] for s in block["steps"] if s[0] == "eval"}
    sites = dict(entry["closures"])
    check(sites and len(sites) == len(entry["closures"]), "missing or duplicate closure placements")
    counts = Counter()
    for local, storage in sites.items():
        step = steps[local]
        check(storage in {"heap", "stack"}, "expected a captured or partial closure")
        if step[3][0] == "closure":
            check(step[4], "expected a capturing closure")
            counts["closure/" + storage] += 1
        else:
            same("partial application", ["apply"], step[3])
            callee, _ = step[4]
            same("partial application target", ["global", ["M", "add"]], steps[callee][3])
            counts["app stack" if storage == "stack" else "(app @add"] += 1
    count = counts[needle]
    return [needle, count if case["kind"] == "closureAccessCount" else count > 0]


def placement_after_inlining(case, evidence):
    """Verify the ordinary optimized body alongside the pre-inlining escape decision."""
    normal = evidence["inlined"]
    definition = normal["definition"]
    same("inlined subject", evidence["storage"]["definition"]["id"], definition["id"])
    same("inlined source", evidence["typed"], normal["typed"])
    same("inlined ownership", normal["owned"], digest(definition))
    same("inlined instructions", normal["batch"], digest(normal["instructions"]))
    entry = definition["entry"]
    verify_signature(".".join(definition["id"]), entry["signature"], normal["instructions"])
    if entry["closures"]:
        same("ordinary placement", evidence["answer"], closure_access(case, entry))
        return "same"
    check(case["test"] == "escape::tests::saturated_inline_lambda_still_stack_allocates"
          and evidence["answer"] == ["closure/stack", True],
          "the ordinary body lost an escaping closure")
    [block] = entry["blocks"]
    one, add = block["steps"]
    [argument] = entry["parameters"]
    same("inlined literal", ["literal", 1], one[3])
    same("inlined lambda", [["arithmetic", "+"], [argument, one[1]]], add[3:5])
    same("inlined return", ["return", add[1]], block["exit"])
    return "arithmetic"


def loop_analysis(kind, row):
    """Cross-check the recorded decision against every actual loop edge and use."""
    entry = row["definition"]["entry"]
    params = entry["parameters"]
    origins = {p: p for p in params}
    arities = {}
    edges = []
    for block in entry["blocks"]:
        for step in block["steps"]:
            if step[0] != "eval":
                continue
            op, args = step[3:5]
            if op[0] == "native" and op[1][0] in {"set", "unique"}:
                origins[step[1]] = origins.get(args[0])
            if op[0] == "apply":
                arities.setdefault(args[0], set()).add(len(args) - 1)
        if block["exit"][0] == "recur":
            args = block["exit"][1]
            same("loop back-edge arity", len(params), len(args))
            edges.append(args)
    if kind == "loopLayout":
        check(edges, "layout query lost its recursive loop")
        expected = [all(origins.get(args[i]) == param for args in edges) for i, param in enumerate(params)]
        actual = row["loopFacts"]["layout"]
        same("loop layout on every edge", expected, actual)
        return actual
    counts = dict(entry["counts"])
    eligible = [[param, next(iter(arities[param]))] for i, param in enumerate(params)
                if edges and counts.get(param) == "header" and len(arities.get(param, ())) == 1
                and 0 not in arities[param] and all(args[i] == param for args in edges)]
    target = row["loopFacts"]["callback"]
    same("invariant callback and arity", eligible[0] if eligible else None, target)
    return target[1] if target else None


def verify_storage(case, evidence):
    """Recompute each storage query from the stored ownership and instruction graphs."""
    row = evidence["storage"]
    module = re.search(r"(?m)^\s*module\s+([A-Za-z_][\w']*)", dict(case["files"])[case["focus"]])
    check(module and case.get("query") is True, "invalid storage query source")
    same("storage subject", [module[1], case["name"]], row["definition"]["id"])
    same("storage ownership", evidence["owned"], digest(row["definition"]))
    same("storage instructions", evidence["batch"], digest(row["batch"]))
    verify_signature(module[1] + "." + case["name"], row["definition"]["entry"]["signature"], row["batch"])
    answer = query_answer(case, row)
    same("storage answer", answer, evidence["answer"])
    same("storage predicate", case["expected"], answer)


def storage_answer(kind, row):
    if kind in LOOP_ANALYSES:
        return loop_analysis(kind, row)
    if kind == "escapeArity":
        uses = row["escape"]
        check(len(uses) == len(row["definition"]["entry"]["parameters"])
              and all(v in ("inspected", "retained") or type(v) is int and v > 0 for v in uses),
              "invalid escape profile")
        return [{"inspected": -1, "retained": -2}.get(v, v) for v in uses]
    entry = row["definition"]["entry"]
    shape = entry["signature"]
    steps = [step for b in entry["blocks"] for step in b["steps"]]
    evaluated = {s[1]: s for s in steps if s[0] == "eval"}
    ops = [s[3] for s in evaluated.values()]
    if kind == "builderLength":
        return [{"Param": 0}, {"ResultLen": 4294967295}, 0] in row["resultBounds"]
    if kind == "consumingSlice":
        return any(op[0] == "intrinsic" and op[1][:2] == ["primitive", "fai_bytes_slice"]
                   and op[1][4] == [False] * 3 for op in ops)
    if kind == "invariantLoan":
        owner = entry["parameters"][2]
        loops = [b["exit"][1] for b in entry["blocks"] if b["exit"][0] == "recur"]
        check(loops and all(args[2] == owner for args in loops), "not an invariant array owner")
        return [shape["borrowed"][2], ["dup", owner] in steps, ["drop", owner] in steps]
    if kind in {"hashUpdate", "hashProbe"}:
        callbacks = callback_count(entry, entry["parameters"][1])
        hashes = sum(op[0] == "native" and op[1][0] == "hash" for op in ops)
        if kind == "hashUpdate":
            return [hashes, callbacks]
        loads = sum(op[0] == "native" and op[1][0] == "get" for op in ops)
        targets = [op[1][1] for op in ops if op[0] in {"call", "global"}]
        return [hashes, loads, "insert" in targets, "getOr" in targets, callbacks]
    if kind == "stackCallback":
        [(local, placement)] = entry["closures"]
        binding = evaluated[local]
        if binding[3] == ["apply"]:
            function, _ = binding[4]
            target = evaluated[function][3]
            same("partial target", "global", target[0])
            marker = "app stack @" + target[1][1]
        else:
            same("capturing callback", "closure", binding[3][0])
            marker = "closure/stack"
        [block] = [b for b in entry["blocks"] if binding in b["steps"]]
        after = block["steps"][block["steps"].index(binding) + 1:]
        used = any(s[0] == "eval" and s[3] == ["call", ["ResultCallbacks", "invoke"]]
                   and s[4][0] == local for s in after)
        direct = row["batch"]["functions"][0]
        loop = any(b["exit"][0] == "recur" for b in entry["blocks"])
        return [marker, placement == "stack" and used, shape["result"] == "result",
                loop and direct["signature"]["returns"] == ["i64", "i64"]]
    raise ValueError(f"unknown ownership query: {kind}")


def owner_positions(definition, needle):
    """Use operation positions, never Rust text offsets, to order ownership predicates."""
    check(needle in {"bytesSlice", "bytesSliceOwned", "regexSlice", "letmany", "@cons",
                     "intBox", "(+ ", "dup ", "(dup %0)"}, f"unknown ownership predicate {needle!r}")
    for index, fn in enumerate([definition["entry"], *(f for _, f in definition["lambdas"])]):
        types = dict(fn["registers"])
        steps = [s for b in fn["blocks"] for s in b["steps"]]
        duplicates = {s[1] for s in steps if s[0] == "dup"}
        if needle == "letmany":
            for block in fn["blocks"][1:]:
                for reg in block["params"]:
                    if types[reg] == "result" or isinstance(types[reg], list):
                        yield index, -1, reg
        for pos, step in enumerate(steps):
            if step[0] == "dup":
                if needle == "dup " or (needle == "(dup %0)" and index == 0 and step[1] == fn["parameters"][0]):
                    yield index, pos, 0
                continue
            if step[0] != "eval":
                continue
            _, reg, _, op, args, _ = step
            found = False
            if needle == "letmany":
                # A split call or conversion defines multiple lanes with one binding.
                found = ((types[reg] == "result" or isinstance(types[reg], list))
                         and op[0] in {"call", "native", "decode"})
            elif needle in {"bytesSlice", "bytesSliceOwned"}:
                found = (op == ["native", ["sliceOwned"]]
                         or (needle == "bytesSlice" and op == ["native", ["slice"]]))
            elif needle == "regexSlice":
                found = (op == ["native", ["regexSliceParts"]]
                         or (op[0] == "intrinsic" and op[1][:2] == ["primitive", "fai_regex_slice_borrowed"]))
            elif needle == "intBox":
                # Rust's explicit IntBox is a shared peer. Ordinary implicit
                # conversion at an individual uniform use is not an IntBox.
                found = op == ["box"] and types[args[0]] == "int" and reg in duplicates
            elif needle == "(+ ":
                found = op == ["arithmetic", "+"] and types[reg] == "int"
            elif needle == "@cons":
                found = op[0] in {"call", "global"} and op[1] == ["M", "cons"]
            if found:
                yield index, pos, 0


def owner_predicate(kind, needles, definition):
    if kind == "ownerOpOrder":
        left, right = needles
        # Rust compares Option<usize>, where a missing occurrence sorts first.
        a = next(owner_positions(definition, left), ())
        b = next(owner_positions(definition, right), ())
        return [left, right, a < b]
    [needle] = needles
    count = sum(1 for _ in owner_positions(definition, needle))
    return [needle, count if kind == "ownerOpCount" else count > 0]


def cell_access(entry, needle):
    """Look for the container, component lifetime, and number of continuations."""
    blocks = entry["blocks"]
    steps = [s for b in blocks for s in b["steps"]]
    if needle == "letmany":
        types = dict(entry["registers"])
        return sum(isinstance(types[i], list) and types[i][0] == "fields"
                   for block in blocks[1:] for i in block["params"])
    if needle in {"drop ", "reset "}:
        return sum(s[0] == needle.strip() for s in steps)
    if needle == "dup ":
        # Part acquires a reference to the component while its group
        # remains an owner. The native implementation emits fai_dup here.
        return sum(s[0] == "dup" or (s[0] == "eval" and s[3][0] == "part") for s in steps)
    op = {"(app %": "apply", "(data ": "make"}[needle]
    return sum(s[0] == "eval" and s[3][0] == op for s in steps)


def entry_ops(row):
    [entry] = [fn for fn in row["batch"]["functions"] if fn["export"]]
    return entry, [op for block in entry["blocks"] for op in block["ops"]]


def storage(row, expected):
    entry = row["definition"]["entry"]
    closures = [(s[1], s[3][1], len(s[4])) for b in entry["blocks"] for s in b["steps"]
                if s[0] == "eval" and s[3][0] == "closure"]
    same("closure count", 1, len(closures))
    [(local, index, captures)] = closures
    same("closure placement", expected, dict(entry["closures"])[local])
    machine, ops = entry_ops(row)
    addresses = [op["address"] for op in ops if "address" in op]
    same("captured environment", expected != "static", captures > 0)
    symbol = f"lambda_{index}" + ("_closure" if expected == "static" else "")
    same("closure address", True, symbol in addresses)
    same("heap construction", int(expected == "heap"),
         sum(op["call"][0] == "fai_make_closure" for op in ops if "call" in op))
    same("frame descriptor", expected == "stack", "FAI_STACK_CLOSURE_DESC" in addresses)
    if expected == "stack":
        slots = [machine["slots"][op["stack"]] for op in ops if "stack" in op and op["stack"] >= 2]
        same("captured frame size", [48 + 8 * captures], slots)


def bounds(row, expected):
    """Check the lowered decision and the actual slot operation and fault blocks."""
    action, policy, lane = expected
    machine, ops = entry_ops(row)
    accesses = [s[3][1] for b in row["definition"]["entry"]["blocks"] for s in b["steps"]
                if s[0] == "eval" and s[3][0] == "native" and s[3][1][0] in ("get", "set")]
    same("array operation", True, any(op[0] == action for op in accesses))
    same("array bounds policy", [policy] * len(accesses), [op[-1] for op in accesses])
    faults = []
    for block in machine["blocks"]:
        for i, op in enumerate(block["ops"]):
            if "call" not in op or op["call"][0] not in ("fai_array_index_panic", "fai_bce_unsound_panic"):
                continue
            same("terminal index fault", [i + 1, "trap"], [len(block["ops"]), block["exit"]])
            faults.append(op["call"][0])
    if policy == "proven":
        same("no redundant bounds checks", [], faults)
    else:
        fault = "fai_bce_unsound_panic" if policy == "shadow" else "fai_array_index_panic"
        same("checked access", [fault], faults)
        same("unsigned index bounds", True, any(op.get("bin", [None])[0] == "ult" for op in ops))
    if action == "set":
        same("check unique ownership", True, any("atomicLoad" in op for op in ops))
        same("array store", True, any(op["store"][2] == 32 for op in ops if "store" in op))
    else:
        loads = [op["load"] if "load" in op else ["i64", *op["readonly"]]
                 for op in ops if "load" in op or "readonly" in op]
        same("inline slot loads", sum(op[0] == "get" for op in accesses),
             sum(op[0] == lane and op[2] == 32 for op in loads))
        if lane == "f64" and policy == "checked":
            same("float buffer accesses", [["i64", 24], ["f64", 32]], [[t, n] for t, _, n in loads])
            same("direct f64 slot load", False, any("bitcast" in op for op in ops))


def recursive_storage(row, expected):
    """Check the release point and each sibling branch in independently verified blocks."""
    release, folded = expected
    definition = row["definition"]
    blocks = {b["label"]: b for b in definition["entry"]["blocks"]}
    crossed, constructed = set(), set()
    freed = False
    for block in blocks.values():
        live = {key for key, _ in block["storage"]}
        for step in block["steps"]:
            if step[0] == "reset":
                live.add(step[1])
            if step[0] != "eval":
                continue
            op, token = step[3], step[-1]
            if op[0] == "call":
                if folded:
                    same("inlined constructor", False, op[1] == [definition["id"][0], folded])
                if op[1] == definition["id"]:
                    same("reset before recursion", True, any(type(k) is int for k in live))
                    crossed.update(k for k in live if type(k) is int)
            if token is not None:
                if op[0] == "make":
                    constructed.add(token)
                live.remove(token)
        dest = block["exit"]
        targets = dest[2:] if dest[0] == "branch" else dest[1:2] if dest[0] == "jump" else []
        for index, tokens in enumerate(block["free"]):
            if any(type(t) is int for t in tokens) and (not targets or blocks[targets[index]]["exit"] != ["trap"]):
                freed = True
    same("recursive reconstruction", True, bool(crossed) and crossed <= constructed)
    same("release on a non-constructing branch", release, freed)


def option_wire(expected, entry):
    """Compare the representation of each serialized constructor, test and projection."""
    def markers(tree):
        if isinstance(tree, list):
            for item in tree:
                yield from markers(item)
        elif isinstance(tree, dict):
            for name, value in tree.items():
                if name == "Prim" and value["op"] == "Eq":
                    lhs, rhs = (arg["kind"] for arg in value["args"])
                    if "DataTag" in lhs:
                        yield "test", rhs["Lit"]["Int"]
                if name in ("DataField", "DataTag", "MakeData") and value.get("niche"):
                    marker = {"A": "pointerOption", "B": "option"}[value["niche"]]
                    if name == "MakeData":
                        yield ("tagged" if value["tag"] else "empty"), marker
                    else:
                        yield ("tag" if name == "DataTag" else "payload"), marker
                yield from markers(value)
    wanted = list(markers(expected))
    types = dict(entry["registers"])
    actual = []
    # A single tag register can serve several tests. Compare the marker
    # at every use and the literal it is tested against, preserving multiplicity.
    tags, literals, comparisons = {}, {}, []
    for block in entry["blocks"]:
        for step in block["steps"]:
            if step[0] != "eval":
                continue
            _, reg, _, op, args, _ = step
            if op[0] == "tag":
                tags[reg] = types[args[0]]
            elif op[0] == "literal":
                literals[reg] = op[1]
            elif op == ["compare", "="]:
                comparisons.append(args)
            elif op[0] in {"empty", "tagged", "payload"}:
                layout = types[args[0] if op[0] == "payload" else reg]
                actual.append((op[0], layout))
    tested = set()
    for left, right in comparisons:
        tag, literal = (left, right) if left in tags else (right, left)
        if tag in tags and literal in literals:
            tested.add(tag)
            actual.extend([("tag", tags[tag]), ("test", literals[literal])])
    same("untested option tags", [], sorted(tags.keys() - tested))
    check(len({value for op, value in wanted if op != "test"}) == 1,
          "missing or mixed reference markers")
    same("serialized option layouts", sorted(wanted), sorted(actual))


def backend(case, row):
    expected, kind = case["expected"], case["kind"]
    entry = row["definition"]["entry"]
    shape = entry["signature"]
    steps = [step for block in entry["blocks"] for step in block["steps"]]
    ops = [step[3] for step in steps if step[0] == "eval"]
    if kind in STORAGE:
        same("storage predicate", expected, query_answer(case, row))
    elif kind == "ownership":
        same("soundness request", None, expected)
    elif kind == "ownershipGraph":
        bootstrap_expression.ownership(expected, row["definition"], same)
    elif kind == "wholeProgram":
        same("program entry", expected[0], ".".join(row["definition"]["id"]))
    elif kind in {"slotAccess", "cellAccess", "cellAccessCount", "boxedControl"}:
        same("projection access", expected, query_answer(case, row))
    elif kind in {"ownerOp", "ownerOpCount", "ownerOpOrder"}:
        same("ownership operation", expected, query_answer(case, row))
    elif kind in {"sequenceAccess", "sequenceAccessCount", "loopAccess", "callerAccess"}:
        same("sequence operation", expected, query_answer(case, row))
    elif kind in {"iterations", "pairedIterations"}:
        same("independent iteration workers", expected, query_answer(case, row))
    elif kind in {"constructorAccess", "resultAccess"}:
        same("constructor reduction", expected, query_answer(case, row))
    elif kind == "affine":
        same("affine directions", expected, query_answer(case, row))
        affine(row)
    elif kind in {"arrayLoop", "stringLoop"}:
        same("private buffer loop", expected, query_answer(case, row))
        buffer_loop(row)
    elif kind == "dyingFields":
        same("transferred fields", expected, query_answer(case, row))
    elif kind == "lowerDiagnostics":
        same("lowering diagnostics", expected, query_answer(case, row))
    elif kind in {"foreignArity", "foreignTypes"}:
        foreign_entry(case, row)
    elif kind == "localClosure":
        local_closure(case, row)
    elif kind == "functionValue":
        scope, name, saved = expected
        globals_ = [s for s in steps if s[0] == "eval" and s[3][0] == "global"]
        same("function value", [["global", [scope, name]]], [s[3] for s in globals_])
        partial = [s[4] for s in steps if s[0] == "eval" and s[3][0] == "apply"]
        same("saved arguments", [saved] if saved else [], [len(args) - 1 for args in partial])
        if saved:
            same("saved function", globals_[0][1], partial[0][0])
    elif kind in {"ordinaryCall", "nonWrapper"}:
        same("remaining direct call", [expected], [".".join(op[1]) for op in ops if op[0] == "call"])
    elif kind == "recordOffset":
        target, offset = expected
        [call] = [s for s in steps if s[0] == "eval" and s[3][0] == "call" and ".".join(s[3][1]) == target]
        [first, last] = call[4]
        sources = {s[1]: s[3] for s in steps if s[0] == "eval"}
        same("leading offset evidence", [["literal", offset], ["make", 0]], [sources[first], sources[last]])
        same("offset and record argument layout", ["int", "word"],
             [dict(entry["registers"])[i] for i in call[4]])
    elif kind == "intrinsic":
        same("terminal primitive", [expected], [op[1][1] for op in ops if op[0] == "intrinsic"])
        same("forwarding calls", [], [op for op in ops if op[0] in {"apply", "call"}])
    elif kind == "floatAccumulator":
        same("generated Float folds", 1, len(row["generated"]))
        body = next(iter(row["generated"].values()))["definition"]["entry"]
        same("float fold result", rust_rep(expected), body["signature"]["result"])
        same("float fold state", "float", body["signature"]["arguments"][3])
    elif kind == "chunkFold":
        retained, loops, allocates = expected
        same("materialized concatenation", retained, sequence_access(row, "@concat") > 0)
        if not retained:
            same("chunk traversal count", loops, len(row["generated"]))
            cells = any(step[3][:2] == ["make", 1] for component in row["generated"].values()
                        for step in instructions(component))
            same("chunk loop allocations", allocates, cells)
    elif kind == "storage":
        storage(row, expected)
    elif kind == "bounds":
        bounds(row, expected)
    elif kind == "recursiveStorage":
        recursive_storage(row, expected)
    elif kind in ("entryBounds", "resultBounds"):
        for edge in expected:
            same(kind, True, edge in row[kind])
    elif kind == "unbounded":
        same(kind, [], [edge for edge in row["entryBounds"] if edge[:2] == expected])
    elif kind == "unknownEntry":
        same(kind, [[], []], [expected, row["entryBounds"]])
    elif kind == "lengths":
        same(kind, sorted(expected), sorted(row[kind]))
    elif kind == "helper":
        same("helper arity", expected, row["helper"])
    elif kind == "variants":
        same("scalar variant count", expected, len(row["generated"]))
        for symbol, variant in row["generated"].items():
            convention = variant["definition"]["entry"]["signature"]
            same("scalar variant result", "int", convention["result"])
            same("removed scalar control", ["int"], convention["arguments"])
            check(symbol.startswith(".".join(row["definition"]["id"]) + "$loop$-"),
                  "specialized entry lacks its source owner")
    elif kind in {"application", "total"}:
        arity = row["typed"]["source"]["signature"][0]
        same("application arities", arity + 2, len(row["total"]))
        count, total = expected if kind == "application" else (arity, expected)
        same(kind, total, row["total"][count])
    elif kind == "wrapper":
        if expected is not None:
            op, slots = expected
            name = {"IntAdd": "+", "IntSub": "-", "IntMul": "*", "IntDiv": "/", "IntRem": "%",
                    "ArrayGet": "arrayGet", "ArraySet": "arraySet", "ArrayPush": "arrayPush"}[op]
            expected = [name, slots]
        same("primitive and slot permutation", expected, row["wrapper"])
    elif kind == "references":
        scope = row["definition"]["id"][0]
        globals_ = {op[1][1] for _, _, _, op, _, _ in instructions(row)
                    if op[0] in {"call", "global"} and op[1][0] == scope
                    and "$loop$" not in op[1][1] and op[1][1] != case["name"]}
        same("remaining same-file references", expected, sorted(globals_))
    elif kind == "reduced":
        operations = [s[3] for s in instructions(row)]
        same("residual function values", [], [op for op in operations
                                              if op[0] in {"closure", "apply", "global"}])
        same("residual calls", [], [op for op in operations
                                     if op[0] == "call" and "$loop$" not in op[1][1]])
        arithmetic = Counter(op[1] for op in operations if op[0] == "arithmetic")
        for operator, minimum in Counter(expected).items():
            same("inlined arithmetic " + operator, True, arithmetic[operator] >= minimum)
    elif kind == "primitive":
        same("direct primitive", True, any(s[3][:1] == ["native"] and s[3][1][0] == expected
                                          for s in instructions(row)))
        same("wrapper call", [], [s[3] for s in instructions(row) if s[3][0] in {"call", "apply"}])
    elif kind == "permuted":
        operation, slots = expected
        values = [entry["parameters"][i] for i in slots]
        same("primitive argument slots", [values], [s[4] for s in steps if s[0] == "eval"
                                                    and s[3][0] == "native" and s[3][1][0] == operation])
    elif kind == "foreign":
        same("foreign symbol", [expected], [op[1] for op in ops if op[0] == "foreign"])
        same("wrapper calls", [], [op for op in ops if op[0] in {"call", "apply"}])
    elif kind in {"sequence", "forcingOrder"}:
        observed = []
        for op in ops:
            if op[0] == "arithmetic":
                observed.append(op[1])
            elif op[0] == "call":
                observed.append(".".join(op[1]))
            elif op[0] == "native":
                observed.append(op[1][0])
        same("operand order", expected, observed)
    elif kind in {"terms", "parameter", "permutation"}:
        typed = row["typed"]
        nodes = dict(typed["nodes"])
        root = nodes[typed["root"]]
        terms = dict(typed["source"]["terms"])
        binders = dict(typed["source"]["locals"])
        pool = typed["source"]["types"]
        if kind == "terms":
            same("binary operation", ["binary", "+"], root[:2])
            ordered = [typed["root"], *root[2:]]
            same("expression coverage", sorted(nodes), sorted(ordered))
            same("term types", [["apply", name, []] for name in expected],
                 [pool[terms[i]] for i in ordered])
        else:
            params = [pattern[1] for _, pattern in typed["parameters"]]
            if kind == "parameter":
                same(kind, ["local", params[expected]], root)
            else:
                same("tuple", "tuple", root[0])
                same("independent parameter types", len(params), len({binders[p] for p in params}))
                for index, site in zip(expected, root[1], strict=True):
                    same("argument reference", ["local", params[index]], nodes[site])
                    same("argument type", binders[params[index]], terms[site])
    elif kind == "literal":
        typed = row["typed"]
        root = dict(typed["nodes"])[typed["root"]]
        same("literal match", "match", root[0])
        pattern = root[2][0][0]
        same("decoded literal", ["test", expected], pattern[1])
    elif kind == "expression":
        return {bootstrap_expression.compare(case, row, same): 1}
    elif kind == "optionWire":
        option_wire(expected, entry)
    elif kind == "resolvedCalls":
        same("entry arity", expected, len(entry["parameters"]))
        typed = row["typed"]
        targets = {tuple(key): value for key, value in typed["source"]["targets"]}
        for target in typed["globals"]:
            same("resolved global", True, tuple(target) in targets and targets[tuple(target)][0] != "missing")
    elif kind in {"lower", "rc"}:
        same("arity", expected, len(shape["arguments"]))
    elif kind == "borrow":
        same(kind, expected, shape["borrowed"])
    elif kind == "escape":
        uses = row["escape"]
        check(all(use in ("inspected", "retained") or (type(use) is int and use > 0)
                  for use in uses), "invalid closure escape requirement")
        same("escape", expected, [use != "inspected" for use in uses])
    elif kind == "reuseSignature":
        same(kind, expected, [] if shape["reuse"] is None else [shape["reuse"]])
    elif kind == "reuseEntry":
        same(kind, expected, shape["reuse"] is not None)
    elif kind == "forwards":
        calls = [step for step in steps if step[0] == "eval" and step[3][0] == "call"
                 and ".".join(step[3][1]) == expected]
        same("forwarded call", True, bool(calls))
        same("forwarded tokens", True, all(type(step[-1]) is int for step in calls))
    elif kind == "reuse":
        reset = {step[1] for step in steps if step[0] == "reset"}
        reused = {step[-1] for step in steps if step[0] == "eval" and step[3][0] == "make"
                  and type(step[-1]) is int}
        same(kind, expected, bool(reset & reused))
        if not expected:
            same("no reset", [], sorted(reset))
    elif kind == "update":
        same(kind, expected, any(op[0] in {"update", "updateAt"} for op in ops))
    elif kind == "tags":
        same(kind, expected, sum(op[0] == "tag" for op in ops))
    elif kind == "fixedPoint":
        same(kind, expected, fixed_point(entry))
    elif kind == "loop":
        exits = {block["exit"][0] for block in entry["blocks"]}
        order = {block["label"]: i for i, block in enumerate(entry["blocks"])}
        back = any(b["exit"][0] == "jump" and order[b["exit"][1]] <= order[b["label"]]
                   for b in entry["blocks"])
        same(kind, expected, "link" if "link" in exits else "recur" if "recur" in exits or back else "ordinary")
    elif kind == "fusion":
        calls = {".".join(op[1]) for op in ops if op[0] in {"call", "global"}}
        same("synthesized loops", expected, sum("$loop$" in name for name in calls))
    elif kind in {"abi", "instructions"}:
        abi = expected if kind == "abi" else expected[0]
        same("ABI", [list(map(rust_rep, abi["params"])), rust_rep(abi["ret"])],
             [shape["arguments"], shape["result"]])
    else:
        raise ValueError(f"missing backend comparison: {kind}")
    return {kind: 1}
