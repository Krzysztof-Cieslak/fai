"""Verify replay of generated type equations, reification, offset keys and literal inputs."""

from collections import defaultdict
import re

from bootstrap_native import check
from bootstrap_observations import same, solved
import bootstrap_shapes as shapes


# One trial may run two independent computations. The second is a reversed
# equation, a repeated read or the other spelling of the same input.
TYPES = {
    "prop_tests::unify_is_reflexive": ("typeEquation", "same", 1),
    "prop_tests::unify_is_symmetric": ("typeEquation", "pair", 2),
    "prop_tests::unify_makes_sides_equal": ("typeEquation", "pair", 1),
    "prop_tests::fresh_var_unifies_with_anything": ("typeEquation", "fresh", 1),
    "prop_tests::reify_is_stable": ("reifyType", "reify", 2),
    "prop_tests::render_is_stable": ("renderType", "scheme", 2),
    "prop_tests::record_reification_preserves_sharing_under_field_permutation": ("recordScheme", "generalize", 2),
    "evidence::proptests::requirements_are_complete_deduped_and_ordered": ("rowOffsets", "keys", 1),
}
LITERALS = {
    "proptests::decimal_literals_round_trip": ("integerLiteral", 1),
    "proptests::hex_literals_round_trip": ("integerLiteral", 2),
    "proptests::octal_and_binary_round_trip": ("integerLiteral", 2),
    "proptests::underscores_are_ignored": ("integerLiteral", 1),
    "proptests::string_literals_round_trip": ("stringLiteral", 1),
    "proptests::string_decoding_never_panics": ("literalTermination", 2),
}
RAW = {kind for kind, _ in LITERALS.values()}
KINDS = RAW | {kind for kind, _, _ in TYPES.values()}


def identify(binary, case):
    name = case["test"]
    check(case.get("query") is True and len(case["files"]) == 1 and case["files"][0][0] == case["focus"],
          "expected one solver fixture")
    if case["kind"] in RAW:
        check(binary == "fai-core" and case["origin"] == "crates/fai-core/src/proptests.rs"
              and case["library"] == "literal" and case["focus"] == "lexeme" and not case["name"]
              and name in LITERALS and case["kind"] == LITERALS[name][0], "unexpected literal test")
        return
    if name.startswith("evidence::tests::"):
        spec = "rowOffsets", "keys", 1
    else:
        check(name in TYPES, "unexpected type property")
        spec = TYPES[name]
    origin = "evidence" if name.startswith("evidence::") else "prop_tests"
    check(binary == "fai-types" and case["origin"] == f"crates/fai-types/src/{origin}.rs"
          and case["library"] == "type" and case["focus"] == "type.json"
          and (case["kind"], case["name"]) == spec[:2], "incorrect solver operation")


def frame(case):
    if case["kind"] in RAW:
        kind = "integer" if case["kind"] == "integerLiteral" else "string"
        text = case["files"][0][1]
        return "\t".join(["literal", kind, ",".join(map(str, text.encode())) or "-"])
    return "\t".join(["solver", case["name"], " ".join(shapes.tokens(case))])


def literal(case, row):
    raw = case["files"][0][1]
    same("literal input bytes", raw, row["raw"])
    if case["kind"] == "integerLiteral":
        n = int(raw.replace("_", ""), 0)
        check(-(1 << 63) <= n < 1 << 64, "literal outside the trial domain")
        same("signed literal word", n if n < 1 << 63 else n - (1 << 64), row["integer"])
        return row["integer"]
    decoded = isinstance(row.get("decoded"), str)
    failed = isinstance(row.get("error"), str) and bool(row["error"])
    check(decoded != failed and ("error" not in row or not decoded) and ("decoded" not in row or not failed),
          "missing or ambiguous decoder result")
    if case["kind"] == "literalTermination":
        return decoded or failed
    check(decoded and raw.startswith('"') and raw.endswith('"'), "failed to decode a generated string")
    escapes = {"\n": "\\n", "\r": "\\r", "\t": "\\t", "\0": "\\0", '"': '\\"', "\\": "\\\\"}
    same("decoded spelling", raw, '"' + "".join(escapes.get(c, c) for c in row["decoded"]) + '"')
    return list(row["decoded"].encode())


def record(items):
    """Input fields may be unsorted. Preserve each label's original variable."""
    prefix, _, labels = items[-1].partition(":")
    names = labels.split(",")
    check(prefix == "closed" and len(set(names)) == len(names) == len(items) - 1
          and 2 <= len(names) <= 17 and set(names) == {f"item{i}" for i in range(len(names))}
          and all(re.fullmatch(r"var:[0-3]", item) for item in items[:-1]), "invalid record permutation")
    fields = dict(zip(names, items[:-1], strict=True))
    order = sorted(fields)
    return shapes.tree([*(fields[name] for name in order), "closed:" + ",".join(order)])


def tokens(ty):
    """Invert the generated subset of the type protocol for the Rust assertions."""
    if ty[0] == "parameter":
        return [f"var:{ty[1]}"]
    check(ty[0] == "apply", "expected a solved type")
    _, name, fields = ty
    if name == "->":
        left, pure, right = fields
        same("pure generated arrow", ["apply", "!", []], pure)
        return [*tokens(left), *tokens(right), "arrow"]
    if name == "List":
        [child] = fields
        return ["List", *tokens(child), "apply"]
    if name == "*" or name.startswith("#="):
        end = f"tuple:{len(fields)}" if name == "*" else "closed:" + name[2:]
        return [*(token for child in fields for token in tokens(child)), end]
    check(not fields and name in shapes.ATOMS, "unexpected generated type")
    return [name]


def equation(pair):
    """A separate first-order substitution on the finite, pure generated grammar."""
    bindings = {}

    def resolve(term):
        while term[0] == "parameter" and term[1] in bindings:
            term = bindings[term[1]]
        return term

    def expand(term):
        node = resolve(term)
        if node[0] == "parameter":
            return node
        return ["apply", node[1], [expand(child) for child in node[2]]]

    pending = [pair]
    while pending:
        left, right = map(resolve, pending.pop())
        if left == right:
            continue
        if right[0] == "parameter":
            left, right = right, left
        if left[0] == "parameter":
            children = [right]
            while children:
                item = resolve(children.pop())
                if item == left:
                    return None
                if item[0] == "apply":
                    children.extend(item[2])
            bindings[left[1]] = right
        elif left[1] != right[1] or len(left[2]) != len(right[2]):
            return None
        else:
            pending.extend(zip(left[2], right[2], strict=True))
    return solved([expand(term) for term in pair])


def offsets(ty):
    rows = defaultdict(set)
    pending = [ty]
    while pending:
        item = pending.pop()
        if item[0] != "apply":
            continue
        _, name, fields = item
        if name.startswith("#+"):
            rows[fields[-1][1]].update(name[2:].split(","))
        pending.extend(reversed(fields))
    return [[index, label] for index, labels in rows.items() for label in sorted(labels)]


def project(case, row):
    kind = case["kind"]
    if kind in RAW:
        return literal(case, row)
    items = shapes.tokens(case)
    same("ordered solver operands", items, row["tokens"])
    same("solver operation", case["name"], row["operation"])
    ty = record(items) if kind == "recordScheme" else shapes.tree(items)
    same("solver input", ty, row["type"])
    result = row["result"]
    if kind == "rowOffsets":
        same("row and label order", offsets(ty), result)
        return result
    if kind == "renderType":
        check(isinstance(result, str) and result, "missing rendered scheme")
        return result
    if kind == "typeEquation":
        if case["name"] == "same":
            pair = [ty, ty]
        elif case["name"] == "fresh":
            pair = [["parameter", 4], ty]
        else:
            check(ty[:2] == ["apply", "*"] and len(ty[2]) == 2, "expected two shared operands")
            pair = ty[2]
        same("most general unifier", equation(pair), result)
        return None if result is None else list(map(tokens, result))
    same("reified type and sharing", solved([ty]), result)
    [answer] = result
    if kind == "recordScheme":
        return [sorted({field[1] for field in answer[2]}), tokens(answer)]
    return tokens(answer)


def trials(name, measured):
    if name not in TYPES and name not in LITERALS:
        return
    count = TYPES[name][2] if name in TYPES else LITERALS[name][1]
    same("complete property observations", 256 * count, len(measured))
    if count == 1:
        return
    rows = [item["evidence"]["trace"] for item in measured]
    for first, second in zip(rows[::2], rows[1::2], strict=True):
        if name == "prop_tests::unify_is_symmetric":
            same("reverse equation", list(reversed(first["type"][2])), second["type"][2])
        elif name == "prop_tests::record_reification_preserves_sharing_under_field_permutation":
            same("permuted records", first["type"], second["type"])
        elif name.endswith("string_decoding_never_panics"):
            same("second unterminated lexeme", '"' + first["raw"], second["raw"])
        elif name.endswith("hex_literals_round_trip"):
            same("uppercase spelling", first["raw"].upper(), second["raw"])
        elif name.endswith("octal_and_binary_round_trip"):
            same("binary spelling", bin(int(first["raw"], 8)), second["raw"])
        else:
            same("independent repeat", first, second)
