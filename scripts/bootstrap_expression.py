"""Compare Rust wire expressions with the value graph of checked Fai blocks.

Only handle the operations in the lowering examples. New operations have to
be reviewed explicitly; an unsupported node must never compare as a wildcard.
"""

from collections import Counter

from bootstrap_native import check


def condition(op, left, right):
    # Literal patterns put the immediate on opposite sides of the test.
    if op == "Eq" and left[0] in ("int", "immediate") and right[0] not in ("int", "immediate"):
        left, right = right, left
    return op, left, right


def immediate(n):
    return "immediate", 2 * n + 1


def inputs(fn, captures, depth):
    check(len(captures) == len(fn["captures"]), "missing captured operand")
    params = fn["params"] if "params" in fn else fn["parameters"]
    env = dict(zip(fn["captures"], captures, strict=True))
    env.update((p, ("arg", depth, i)) for i, p in enumerate(params))
    check(len(env) == len(captures) + len(params), "duplicate function local")
    return env


def closure(storage, fn, captures, body):
    # Order in the environment is private. Check the actual substitution
    # inside the lifted body, as well as the set and multiplicity of captures.
    params = fn["params"] if "params" in fn else fn["parameters"]
    return "closure", storage.lower(), len(params), sorted(captures, key=repr), body


def reference(functions, events=None):
    """Project the original Core tree, preserving let sharing and exact literal bits."""
    counts = Counter()

    def visit(term, env, depth):
        kind = term["kind"]
        if kind == "Error":
            return ("trap",)
        [(op, data)] = kind.items()
        if op == "Local":
            return env[data]
        if op == "Global":
            return "global", data["module"], data["name"]
        if op == "Lit":
            if data == "Unit":
                return immediate(0)
            [(name, value)] = data.items()
            if name == "Char":
                return immediate(ord(value))
            if name == "Bool":
                return immediate(int(value))
            if name == "Str":
                return "text", bytes(value).decode()
            check(name in ("Int", "Float"), f"unknown literal {name}")
            return name.lower(), value
        if op == "Let":
            value = visit(data["value"], env, depth)
            return visit(data["body"], {**env, data["local"]: value}, depth)
        if op in ("Dup", "Drop"):
            check(events is not None, "unexpected ownership operation before reference counting")
            events.append((depth, op.lower(), env[data["local"]]))
            return visit(data["body"], env, depth)
        if op == "If":
            return ("if", *(visit(data[k], env, depth) for k in ("cond", "then", "els")))
        if op == "MakeClosure":
            nested = functions[data["func"]]
            captures = [env[key] for key in data["captures"]]
            body = visit(nested["body"], inputs(nested, captures, depth + 1), depth + 1)
            return closure(data["alloc"], nested, captures, body)
        if op in ("DataTag", "DataField"):
            base = visit(data["base"], env, depth)
            if op == "DataTag":
                counts["tag"] += 1
                return "tag", base
            index = data["index"]
            if "Const" in index:
                return "field", index["Const"], base
            dyn = index["Dyn"]
            check(dyn["base"] == 0, "unsupported nonzero fixed offset")
            return "fieldAt", base, env[dyn["evidence"]]
        if op == "App":
            callee = visit(data["func"], env, depth)
        args = [visit(item, env, depth) for item in data["args"]]
        if op == "MakeData":
            return ("make", data["tag"], *args) if args else immediate(data["tag"])
        if op == "App":
            if callee == ("global", "Prelude", "++") and len(args) == 2:
                check(term["ty"] == "Str" and all(a["ty"] == "Str" for a in data["args"]),
                      "invalid Prelude concatenation")
                return "StrConcat", *args
            return "apply", callee, *args
        if op == "Foreign":
            check(data["marshalled"], "expected a user foreign declaration")
            return "foreign", data["symbol"], *args
        check(op == "Prim", f"unsupported wire operation {op}")
        name = data["op"]
        if name == "Eq":
            return condition(name, *args)
        if name in ("IntAdd", "IntSub"):
            counts[name] += 1
        return name, *args

    entry = functions[0]
    return visit(entry["body"], inputs(entry, [], 0), 0), dict(counts)


def lowered(definition, events=None):
    """Follow SSA values, stripping only representation changes at uniform boundaries."""
    functions = dict(definition["lambdas"])
    counts = Counter()

    def run(fn, captures, depth):
        blocks = {item["label"]: item for item in fn["blocks"]}
        types = dict(fn["registers"])
        placement = dict(fn["closures"])
        seen = set()

        def operation(index, op, regs, env):
            name, *fields = op
            args = [env[r] for r in regs]
            if name == "literal":
                [value] = fields
                if types[index] == "float":
                    return "float", value % (1 << 64)
                check(types[index] == "int", "invalid scalar literal")
                return "int", value
            if name in ("immediate", "text"):
                return tuple(op)
            if name in ("box", "unbox") or (name == "native" and fields[0][0] == "tagInteger"):
                [value] = args
                return value
            if name == "make":
                return name, fields[0], *args
            if name == "tag":
                counts["tag"] += 1
                return "tag", *args
            if name == "field":
                return "field", fields[0], *args
            if name in ("apply", "fieldAt"):
                return name, *args
            if name == "closure":
                nested = functions[fields[0]]
                return closure(placement[index], nested, args, run(nested, args, depth + 1))
            if name == "foreign":
                return name, fields[0], *args
            if name == "intrinsic" and fields[0][:2] == ["primitive", "fai_string_concat"]:
                string = ["apply", "String", []]
                check(len(args) == 2 and types[index] == "word"
                      and all(types[r] == "word" for r in regs)
                      and fields[0][2:] == [[string, string], string, [False, False]],
                      "invalid concatenation inputs")
                return "StrConcat", *args
            if name in ("call", "global"):
                target = ("global", *fields[0])
                return ("apply", target, *args) if args else target
            if name == "arithmetic":
                kind = {"+": "IntAdd", "-": "IntSub"}[fields[0]]
                check(types[index] == "int", "expected integer arithmetic")
                counts[kind] += 1
                return kind, *args
            if name == "negate":
                check(types[index] == "float", "expected Float negation")
                return "FloatNeg", *args
            if name == "native" and fields[0][0] == "immediateCompare":
                [(_, operator)] = fields
                check(types[index] == "word" and [types[r] for r in regs] == ["word", "word"],
                      "invalid immediate comparison layout")
                check(operator in ("=", "<>"), f"unsupported immediate comparison {operator}")
                equal = condition("Eq", *args)
                return equal if operator == "=" else ("Not", equal)
            if name == "compare":
                symbol = fields[0]
                if symbol in ("=", "<>"):
                    equal = condition("Eq", *args)
                    return equal if symbol == "=" else ("Not", equal)
                check(symbol == "<", f"unsupported comparison {symbol}")
                if types[regs[0]] == "word":
                    return "IntLt", ("Compare", *args), ("int", 0)
                return ("FloatLt" if types[regs[0]] == "float" else "IntLt"), *args
            raise ValueError(f"unsupported lowering operation {op}")

        def path(label, inherited):
            check(label not in seen, "expected an acyclic expression without joins")
            seen.add(label)
            block = blocks[label]
            env = inherited.copy()
            for step in block["steps"]:
                if step[0] == "eval":
                    _, index, _, op, args, _ = step
                    check(index not in env, "duplicate value definition")
                    env[index] = operation(index, op, args, env)
                elif events is not None:
                    check(step[0] in {"dup", "drop"}, "unexpected ownership operation in linear fixture")
                    events.append((depth, step[0], env[step[1]]))
            kind, *args = block["exit"]
            if kind == "return":
                return env[args[0]]
            if kind == "trap":
                return ("trap",)
            check(kind == "branch", f"unsupported expression exit {kind}")
            return "if", env[args[0]], path(args[1], env), path(args[2], env)

        result = path(0, inputs(fn, captures, depth))
        check(seen == blocks.keys(), "unvisited expression block")
        return result

    return run(definition["entry"], [], 0), dict(counts)


def ownership(expected, definition, same):
    """Compare the owner of each ordered duplication and release, including captures."""
    borrowed, functions = expected
    entry = definition["entry"]
    same("owner inputs", len(functions[0]["params"]), len(entry["parameters"]))
    same("owner loans", borrowed, entry["signature"]["borrowed"])
    before, after = [], []
    same("owned value graph", reference(functions, before), lowered(definition, after))
    same("ordered count operations", before, after)


def strings(node):
    """Retain literal multiplicity when branches share a continuation."""
    if isinstance(node, list):
        for child in node:
            yield from strings(child)
    elif isinstance(node, dict):
        if "Str" in node:
            yield bytes(node["Str"]).decode()
        else:
            for child in node.values():
                yield from strings(child)


def compare(case, row, same):
    expected = case["expected"]
    definition = row["definition"]
    same("expression arity", len(expected[0]["params"]), len(definition["entry"]["parameters"]))
    # Pattern tests also exercise shared continuation blocks. Tree expansion
    # would duplicate those blocks and lose the very property being checked.
    name = case["test"]
    if name in {"tests::nested_alternatives_share_the_selected_body_and_the_next_arm",
                "tests::nested_rejections_keep_a_single_nontrivial_fallback"}:
        wanted = sorted(strings(expected))
        actual = sorted(s[3][1] for b in definition["entry"]["blocks"] for s in b["steps"]
                        if s[0] == "eval" and s[3][0] == "text")
        check(wanted, "missing reference text")
        same("shared arm literals", wanted, actual)
        return "armLiterals"
    if name in {"tests::a_match_observes_its_root_tag_once",
                "tests::nested_matches_keep_separate_tag_observations",
                "tests::a_multi_test_arm_still_observes_its_root_tag_once",
                "tests::list_tag_calculations_keep_their_short_live_ranges"}:
        def tags(node):
            if isinstance(node, list):
                return sum(map(tags, node))
            if isinstance(node, dict):
                return int("DataTag" in node) + sum(map(tags, node.values()))
            return 0
        same("wire tag reads", tags(expected), sum(s[0] == "eval" and s[3][0] == "tag"
                                                  for b in definition["entry"]["blocks"]
                                                  for s in b["steps"]))
        return "wireTags"
    same("lowered expression", reference(expected), lowered(definition))
    if name in {"tests::function_alias_let_is_copy_propagated",
                "tests::transitive_function_alias_is_copy_propagated"}:
        operations = [s[3][0] for block in definition["entry"]["blocks"] for s in block["steps"]
                      if s[0] == "eval"]
        same("saturated alias", ["call"], operations)
    return "valueGraph"
