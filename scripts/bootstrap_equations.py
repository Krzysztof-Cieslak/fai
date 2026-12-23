"""Check conditional branches against a small independent first-order unifier."""

from collections import Counter

import bootstrap_effects as clients
from bootstrap_native import check
import bootstrap_rebuild as rebuild
import bootstrap_scalar as scalar
import compiler


# Variables 0, 1 and 2 are the three arguments x, y and z. Every other term
# is a constructor followed by its children, including the pure arrow's row.
VARIABLES = (0, 1, 2)
PURE = ("!",)
RECORD = "#=p,q"


def terms():
    leaves = (*VARIABLES, ("Bool",), ("String",), ("Char",), ("Unit",))
    yield from leaves
    for name in ("List", "Prelude.Option", "Array"):
        for t in leaves[:4]:
            yield name, t
    for t in leaves[:4]:
        yield "->", ("Bool",), PURE, t
    for name in ("*", RECORD):
        for a, b in ((0, 0), (0, 1), (1, 0), (2, 0), (3, 0), (0, 5), (1, 3), (4, 6)):
            yield name, leaves[a], leaves[b]
    yield "List", ("Prelude.Option", 0)
    yield "Prelude.Option", ("List", 0)
    yield "List", ("*", 0, 1)
    yield RECORD, 0, ("List", 0)
    yield RECORD, ("List", 1), 2
    yield "*", 1, ("Array", 0)
    yield "*", ("List", 1), 0
    yield "Prelude.Option", (RECORD, 2, 1)
    yield "Array", ("Array", 0)


def expression(term):
    if isinstance(term, int):
        return "xyz"[term]
    match term:
        case ("List", t):
            return f"[{expression(t)}]"
        case ("Array", t):
            return f"[| {expression(t)} |]"
        case ("Prelude.Option", t):
            return f"(Some {expression(t)})"
        case ("*", a, b):
            return f"({expression(a)}, {expression(b)})"
        case ("#=p,q", p, q):
            return f"{{ q = {expression(q)}, p = {expression(p)} }}"
        case ("->", ("Bool",), ("!",), t):
            return f"(fun v -> if v then {expression(t)} else {expression(t)})"
        case (name,):
            return {"Bool": "true", "Char": "'λ'", "Unit": "()", "String": '"🔥"'}[name]
        case _:
            raise ValueError(f"unsupported branch term {term!r}")


def solve(left, right):
    """Compute the principal arrow, or the first incompatible equation, by substitution."""
    substitution = {}

    def expand(term):
        if isinstance(term, int):
            return expand(substitution[term]) if term in substitution else term
        return term[0], *map(expand, term[1:])

    def occurs(variable, term):
        if isinstance(term, int):
            return variable == term
        return any(occurs(variable, arg) for arg in term[1:])

    pending = [(left, right)]
    while pending:
        a, b = map(expand, pending.pop())
        if a == b:
            continue
        if isinstance(b, int):
            a, b = b, a
        if isinstance(a, int):
            if occurs(a, b):
                return "FAI3002"
            substitution[a] = b
        elif a[0] != b[0] or len(a) != len(b):
            return "FAI3001"
        else:
            children = list(zip(a[1:], b[1:], strict=True))
            # The literal spells q before p. The type stores p before q.
            pending.extend(children if a[0] == RECORD else reversed(children))
    check(expand(left) == expand(right), "incomplete substitution")
    names = {}

    def encode(term):
        if isinstance(term, int):
            return ["parameter", names.setdefault(term, len(names))]
        return ["apply", term[0], [encode(arg) for arg in term[1:]]]

    result = left
    for param in reversed(VARIABLES):
        result = ("->", param, PURE, result)
    return encode(expand(result))


def batches():
    shapes = list(terms())
    check(len(shapes) == len(set(map(expression, shapes))) == 48, "incomplete type equation domain")
    for left in shapes:
        code = bytearray(b"module Equations\n")
        cases = {}
        for i, right in enumerate(shapes):
            name = f"branch{i:02}"
            code.extend(f"let {name} x y z = if true then {expression(left)} else ".encode())
            start = len(code)
            code.extend(expression(right).encode())
            cases[name] = (solve(left, right), [start, len(code)])
            code.extend(b"\n")
        yield bytes(code), cases


def compare(path, cases, diagnostics, symbols, observed):
    check(all(row["schemaVersion"] == 1 for row in (diagnostics, symbols, observed))
          and not symbols["truncated"] and not observed["warnings"] and observed["module"] == "Equations",
          "incomplete type equation replies")
    signatures = {}
    for symbol in symbols["symbols"]:
        name = symbol["name"]
        check(name not in signatures and symbol["path"] == "Equations." + name,
              f"{name}: duplicate or misplaced definition")
        signatures[name] = symbol["signature"]
    check(signatures.keys() == cases.keys(), "missing or unexpected branch definition")
    expected = []
    for issue in diagnostics["diagnostics"]:
        site = issue["primary"]
        check(site["file"] == path.name and issue["severity"] == "error", "unexpected branch diagnostic")
        expected.append([issue["code"], [site["byteStart"], site["byteEnd"]], issue["message"]])
    actual = []
    for issue in observed["diagnostics"]:
        check(issue["path"] == str(path), "diagnostic for a different branch input")
        actual.append([issue["code"], issue["span"], issue["message"]])
    check(diagnostics["ok"] == observed["ok"] == (not expected), "inconsistent branch check status")
    failures = [(name, answer, span) for name, (answer, span) in cases.items() if isinstance(answer, str)]
    check(len(actual) == len(expected) == len(failures), "missing or unexpected branch diagnostic")
    results = {}
    for (name, code, span), rust, fai in zip(failures, expected, actual, strict=True):
        check(rust == fai and rust[:2] == [code, span], f"{name}: expected {code} at {span}, got {rust} and {fai}")
        results[name] = fai
    bindings = observed["bindings"]
    checked = {k.removeprefix("Equations.") for k in bindings if k.startswith("Equations.")}
    check(checked == cases.keys() - results.keys(), "missing binding or checked definition for a rejected branch")
    for name in sorted(checked):
        answer, _ = cases[name]
        binding = bindings["Equations." + name]
        check(binding["type"] == signatures[name] and binding["value"] == answer,
              f"{name}: expected {signatures[name]} with structure {answer!r}, got {binding!r}")
        results[name] = [binding["type"], binding["value"]]
    return results


def run(tools, binary, directory):
    directory.mkdir()
    path = directory / "Equations.fai"
    counts = Counter()
    records = []
    with scalar.session(lambda _, mode, work: tools("workspace", mode, work), directory / "session") as process:
        def inspect():
            return scalar.exchange(process, "inspect", ["-", path])[0]

        for code, cases in batches():
            path.write_bytes(code)
            diagnostics = clients.reference(binary, path, "check", "--no-examples")
            symbols = clients.reference(binary, path, "query", "symbols")
            actual = inspect()
            check(actual["executions"] > 0 and (not records or actual["revision"] > records[-1]["revision"]),
                  "a changed equation batch reused an old revision")
            result = compare(path, cases, diagnostics, symbols, actual)
            if not records:
                first, initial = code, actual
            counts.update(x if isinstance(x, str) else "principal" for x, _ in cases.values())
            records.append({"source": compiler.file_digest(path), "revision": actual["revision"],
                            "results": rebuild.digest(result)})
        unchanged = inspect()
        path.write_bytes(first)
        clients.check_replay(actual, unchanged, initial, inspect())
    check(counts == {"principal": 400, "FAI3001": 1768, "FAI3002": 136}, "branch equation coverage changed")
    return {"counts": dict(counts), "batches": records}
