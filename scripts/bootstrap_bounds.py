"""Translate recorded difference-constraint operations to a single guarded ANF path."""

import json
import re

from bootstrap_native import check
from bootstrap_observations import same


KIND = "boundsProof"
MIN, MAX = -(1 << 63), (1 << 63) - 1
COMPARE = {"IntGe": ">=", "IntLt": "<", "IntLe": "<="}
OPERATIONS = {"ArrayLength": "length", "ArraySet": "set", "ArrayGet": "get", "ArrayRepeat": "repeat",
              "IntAnd": "and"}
ARITHMETIC = {"IntAdd": "+", "IntSub": "-"}


def identify(case):
    check(case.get("query") and case["library"] == "bounds" and case["kind"] == KIND
          and case["origin"] == "crates/fai-core/src/bounds.rs" and case["test"].startswith("bounds::tests::")
          and len(case["files"]) == 1 and case["files"][0][0] == case["focus"] == "bounds.json",
          "wrong bounds fixture origin")
    events, witness = json.loads(case["files"][0][1])
    check(isinstance(events, list) and all(isinstance(e, str) for e in events), "invalid bounds history")
    check((type(witness) is int and MIN <= witness <= MAX) if "::proptests::" in case["test"]
          else witness is None, "invalid bounds witness")
    return events, witness


def integer(word):
    value = int(word)
    check(MIN <= value <= MAX and str(value) == word, "invalid integer in bounds observation")
    return value


def register(word):
    n = integer(word)
    check(0 <= n < 65536, "local outside the bounds fixture")
    return n


def words(*items):
    return " ".join(map(str, items))


def frame(case):
    """Preserve operation order, including refinements after possibly wrapping arithmetic."""
    events, _ = identify(case)
    steps = []
    written = set()

    def temporary():
        # Synthetic operands are disjoint from all recorded local numbers.
        return 65536 + len(steps)

    def operand(token):
        check(re.fullmatch("[rnl]-?[0-9]+", token), "expected an integer, register or array length")
        if token[0] == "r":
            return register(token[1:])
        slot = temporary()
        if token[0] == "l":
            steps.append(words("length", slot, register(token[1:])))
        else:
            steps.append(words("literal", slot, integer(token[1:])))
        return slot

    def assume(op, a, b):
        left, right = operand(a), operand(b)
        flag = temporary()
        steps.append(words("compare", flag, op, left, right))
        steps.append(words("guard", flag, "true"))

    for event in events:
        match event.split(" "):
            case ["bind", slot, op, *args]:
                slot = register(slot)
                check(slot not in written, "duplicate bounds binding")
                written.add(slot)
                if op == "literal":
                    [value] = args
                    check(value.startswith("n"), "missing integer literal")
                    steps.append(words("literal", slot, integer(value[1:])))
                elif op in COMPARE or op in ARITHMETIC:
                    a, b = map(operand, args)
                    if op in COMPARE:
                        steps.append(words("compare", slot, COMPARE[op], a, b))
                    else:
                        steps.append(words("arithmetic", slot, ARITHMETIC[op], a, b))
                else:
                    check(op in OPERATIONS, "unrecognized bounds transfer")
                    steps.append(words(OPERATIONS[op], slot, *map(operand, args)))
            case ["guard", flag, "true" | "false" as taken]:
                steps.append(words("guard", operand(flag), taken))
            case ["constant" | "minimum" as kind, at, value]:
                assume("=" if kind == "constant" else ">=", at, "n" + value)
            case ["edge", a, b, "0" | "-1" as offset]:
                assume("<" if offset == "-1" else "<=", a, b)
            case _:
                raise ValueError(f"unknown bounds event: {event}")
    match case["name"].split(" "):
        case ["index", array, at]:
            check(array.startswith("l"), "expected an array length")
            query = words("index", operand(at), operand(array))
        case ["bound", a, b]:
            query = words("bound", operand(a), operand(b))
        case ["entails", a, b, offset]:
            query = words("entails", operand(a), operand(b), integer(offset))
        case ["nonnegative", at]:
            query = words("nonnegative", operand(at))
        case ["range", at, lo, hi]:
            same("uniform integer limits", [MIN // 2, MAX // 2], [integer(lo), integer(hi)])
            query = words("tagged", operand(at))
        case _:
            raise ValueError("unknown bounds query")
    return query, ";".join(steps) or "-"


def instruction(step):
    kind, slot, origin, op, args, reuse = step
    check(kind == "eval" and slot == origin and reuse is None, "unexpected bounds instruction")
    if op[0] in {"literal", "arithmetic", "compare"}:
        return words(op[0], slot, op[1], *args)
    check(op[0] == "native", "unexpected call in bounds graph")
    code = op[1]
    if code == ["bits", "and"]:
        return words("and", slot, *args)
    if code in (["get", "int", "checked"], ["set", "int", "checked"], ["length"], ["repeat"]):
        return words(code[0], slot, *args)
    raise ValueError("unknown array or integer operation")


def reconstructed(graph):
    events = []
    *path, trap = graph["entry"]["blocks"]
    check(path and trap["label"] == -1 and not trap["steps"] and trap["exit"] == ["trap"],
          "unexpected rejected branch")
    for label, block in enumerate(path):
        same("bounds block order", label, block["label"])
        events.extend(map(instruction, block["steps"]))
        if label == len(path) - 1:
            same("bounds observation point", ["return", 0], block["exit"])
        else:
            op, flag, yes, no = block["exit"]
            check(op == "branch" and {yes, no} == {label + 1, -1}, "unexpected bounds path")
            events.append(words("guard", flag, "true" if yes == label + 1 else "false"))
    return ";".join(events) or "-"


def interval(limits):
    lo, hi = limits
    check(type(lo) is int and type(hi) is int and MIN <= lo <= hi <= MAX, "invalid proof interval")
    return lo, hi


def trial(case, answer):
    """Check every generated boundary input independently, including vacuous implications."""
    events, witness = identify(case)
    if witness is None:
        return
    adding = case["test"].endswith("guarded_wrapping_add_never_proves_an_invalid_index")
    check(adding or case["test"].endswith("guarded_wrapping_sub_never_proves_an_invalid_index"),
          "unknown generated bounds test")
    length = integer(events[0].split(" ")[-1])
    offset = integer(events[1].split(" ")[-1][1:])
    check(1 <= length < 64 and -128 <= offset < 128, "invalid generated bounds witness")
    tail = ["bind 3 IntGe r1 n0", "guard r3 true", f"bind 4 IntLt r2 n{length}", "guard r4 true"] if adding else [
        "bind 3 IntLe r1 n0", "guard r3 true", "bind 4 IntGe r2 n0", "guard r4 true"]
    op = "IntAdd" if adding else "IntSub"
    same("generated guard sequence", [f"constant l0 {length}", f"bind 2 {op} r1 n{offset}", *tail], events)
    same("generated index", "index l0 r2", case["name"])
    value = (witness + (offset if adding else -offset) - MIN) % (1 << 64) + MIN
    reachable = witness >= 0 and value < length if adding else witness <= 0 and value >= 0
    check(not (answer and reachable) or 0 <= value < length, "proved an invalid wrapping index")


def project(case, row):
    query, path = frame(case)
    same("bounds request", query, row["question"])
    same("ordered ANF operations and guards", path, reconstructed(row["graph"]))
    op = query.partition(" ")[0]
    if op in ("tagged", "nonnegative"):
        lo, hi = interval(row["limits"])
        proof = lo >= 0 if op == "nonnegative" else MIN // 2 <= lo and hi <= MAX // 2
    else:
        left, right = row["limits"]
        lo, hi = interval(left)
        lower, _ = interval(right)
        bound = row["bound"]
        check(bound is None or type(bound) is int and MIN <= bound <= MAX, "invalid difference bound")
        if op == "index":
            proof = lo >= 0 and (hi < lower or bound is not None and bound < 0)
        elif op == "entails":
            proof = bound is not None and bound <= integer(query.split()[-1])
        else:
            proof = bound
    same("bounds conclusion", proof, row["answer"])
    trial(case, proof)
    return row["answer"]
