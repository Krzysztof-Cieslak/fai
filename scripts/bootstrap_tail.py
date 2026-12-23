"""Compare list loop decisions, transfers and destination chains across the two ownership IRs."""

from bootstrap_native import check
from bootstrap_observations import same
from bootstrap_ownership import project
from bootstrap_rebuild import digest


def reference(functions):
    """Read the Rust tree used by the pretty-print assertion, including the unreachable arm."""
    [fn] = functions
    params = fn["params"]
    check(not fn["captures"] and len(params) in (1, 3), "unexpected list loop parameters")
    slots = {key: ("input", i) for i, key in enumerate(params)}
    check(len(slots) == len(params), "duplicate loop parameter")
    body = fn["body"]
    hole = []
    if "HoleStart" in body["kind"]:
        start = body["kind"]["HoleStart"]
        check(start["hole"] not in slots, "destination overwrote a parameter")
        hole = [start["hole"]]
        slots[hole[0]] = ("hole", 0)
        body = start["body"]
    join = body["kind"]["Join"]
    same("loop header", params + hole, join["params"])
    check(bool(hole) == (len(params) == 1), "unexpected destination parameter")
    recycled = []

    def path(expr, env, events, tokens, links):
        def value(node):
            return path(node, env, events, tokens, links)

        kind = expr["kind"]
        if kind == "Error":
            return ("trap",)
        [(op, data)] = kind.items()
        if op == "Local":
            return env[data]
        if op == "Let":
            item = value(data["value"])
            check(data["local"] not in env, "duplicate loop binder")
            env[data["local"]] = item
            return value(data["body"])
        if op == "Lit":
            if data == "Unit":
                return ("empty",)
            return "literal", data["Int"]
        if op == "DataTag":
            check(data["niche"] is None, "expected list tag")
            return "tag", value(data["base"])
        if op == "DataField":
            check(not data["scalar"] and data["niche"] is None, "expected uniform list field")
            argument = value(data["base"])
            index = data["index"]
            if "Const" in index:
                field = ("field", argument, index["Const"])
            else:
                offset = index["Dyn"]
                check(offset["base"] == 0, "nonzero dynamic base")
                field = ("offset", argument, env[offset["evidence"]])
            events.append(field)
            return field
        if op == "Prim":
            left, right = map(value, data["args"])
            if data["op"] == "Eq":
                check(left[0] == "tag" and right[0] == "literal", "unsupported loop decision")
                return "case", left[1], right[1]
            check(data["op"] == "IntAdd", "unexpected loop arithmetic")
            result = ("add", left, right)
            events.append(result)
            return result
        if op == "If":
            test = value(data["cond"])
            check(not events and not links and not tokens and test[0] == "case", "unexpected loop branch")

            def branch(arm):
                steps = []
                end = path(arm, env.copy(), steps, {}, [])
                return steps, end
            return test, branch(data["then"]), branch(data["els"])
        if op in ("Drop", "Dup"):
            term = env[data["local"]]
            # Rust uses uniform slots for the row offset and accumulator.
            # Fai carries both as raw integers, which have no owner.
            if op != "Drop" or data["local"] not in params[:-1]:
                events.append((op.lower(), term))
            return value(data["body"])
        if op == "Reset":
            owner = value(data["value"])
            check(data["token"] not in tokens, "duplicate reset")
            tokens[data["token"]] = owner
            events.append(("reset", owner))
            return value(data["body"])
        if op == "MakeData":
            check(not data["scalars"] and data["niche"] is None, "unexpected cell layout")
            if not data["args"]:
                check(data["tag"] == 0 and data["reuse"] is None, "invalid empty list")
                return ("empty",)
            head, tail = map(value, data["args"])
            check(data["tag"] == 1 and tail == ("empty",), "nonempty recursive slot")
            cell = ("cell", len(events), head)
            events.append(cell)
            if data["reuse"] is not None:
                recycled.append((tokens.pop(data["reuse"]), cell[1]))
            return cell
        if op == "HoleFill":
            same("destination order", ("hole", len(links)), env[data["hole"]])
            cell = value(data["cell"])
            check(cell[0] == "cell" and data["field"] == 1, "invalid recursive destination")
            links.append((cell, data["field"]))
            return "hole", len(links)
        if op == "HoleClose":
            same("terminal destination", ("hole", 0), env[data["hole"]])
            return "finish", value(data["base"])
        if op == "Recur":
            args = list(map(value, data["args"]))
            if hole:
                same("carried destination", ("hole", len(links)), args.pop())
            check(not tokens and len(args) == len(params) and bool(links) == bool(hole),
                  "incomplete loop transfer")
            return "next", links, args
        raise ValueError(f"unsupported reference loop operation {op}")

    return path(join["body"], slots, [], {}, []), recycled


def candidate(definition):
    """Follow the Fai block graph. Validate conversions before comparing logical values."""
    fn = definition["entry"]
    params, types = fn["parameters"], dict(fn["registers"])
    check(not definition["lambdas"] and not fn["captures"] and len(params) in (1, 3),
          "unexpected lifted loop member")
    same("list loop arguments", ["int"] * (len(params) - 1) + ["word"], fn["signature"]["arguments"])
    same("list loop result", "word" if len(params) == 1 else "int", fn["signature"]["result"])
    same("owned list input", [False] * len(params), fn["signature"]["borrowed"])
    project(fn, {tuple(key): val for key, val in definition["calls"]})
    blocks = {block["label"]: block for block in fn["blocks"]}
    visited, recycled = set(), []

    def path(label, env, events):
        check(label not in visited, "repeated non-tail loop branch")
        visited.add(label)
        block = blocks[label]
        live_boxes = set()
        for step in block["steps"]:
            kind, reg = step[:2]
            if live_boxes:
                check(kind == "drop" and reg in live_boxes, "integer owner not released after conversion")
            if kind != "eval":
                check(kind in ("dup", "drop", "reset"), "unknown loop ownership step")
                if kind == "drop" and reg in live_boxes:
                    live_boxes.remove(reg)
                else:
                    events.append((kind, env[reg]))
                continue
            _, _, _, op, args, token = step
            check(reg not in env, "duplicate loop register")
            operands = [env[i] for i in args]
            if op[0] != "make":
                check(token is None, "unexpected token consumer")
            match op, operands:
                case ["tag", ["bit", 0]], [owner]:
                    term = ("bit", owner)
                case ["compare", symbol], [("bit", owner), ("literal", 0)] if symbol in ("=", "<>"):
                    # Nil is the immediate (low bit one), Cons a pointer.
                    term = ("case", owner, 0 if symbol == "<>" else 1)
                case ["literal", n], []:
                    term = ("literal", n)
                case ["immediate", 1], []:
                    term = ("empty",)
                case ["field", offset, 2], [source]:
                    term = ("field", source, offset)
                    events.append(term)
                case ["fieldAt"], [source, evidence]:
                    term = ("offset", source, evidence)
                    events.append(term)
                case ["unbox"], [term]:
                    check(types[args[0]] == "word" and types[reg] == "int" and args[0] not in live_boxes,
                          "invalid integer read")
                    live_boxes.add(args[0])
                case ["box"], [term]:
                    check(types[args[0]] == "int" and types[reg] == "word", "invalid integer slot")
                case ["arithmetic", "+"], [left, right]:
                    check(all(types[k] == "int" for k in [reg, *args]), "expected integer addition")
                    term = ("add", left, right)
                    events.append(term)
                case ["make", 1], [head, ("empty",)]:
                    term = ("cell", len(events), head)
                    events.append(term)
                    if token is not None:
                        recycled.append((env[token], term[1]))
                case _:
                    raise ValueError(f"unsupported list loop operation {op}")
            env[reg] = term
        check(not live_boxes, "unreleased integer slot")
        match block["exit"]:
            case ["branch", flag, yes, no]:
                check(not events and env[flag][0] == "case", "unexpected list test")

                def branch(target, releases):
                    check(releases.count(flag) == 1, "list condition needs a single release")
                    steps = [("drop", env[k]) for k in releases if k != flag]
                    return steps, path(target, env.copy(), steps)
                return env[flag], branch(yes, block["yes"]), branch(no, block["no"])
            case ["return", reg]:
                return ("finish", env[reg]) if len(params) == 1 else env[reg]
            case ["trap"]:
                return ("finish", ("trap",)) if len(params) == 1 else ("trap",)
            case ["link", holes, args]:
                return "next", [(env[cell], index) for cell, index in holes], [env[i] for i in args]
            case ["recur", args]:
                return "next", [], [env[i] for i in args]
            case _:
                raise ValueError("unexpected list loop exit")

    result = path(0, {reg: ("input", i) for i, reg in enumerate(params)}, [])
    check(visited == blocks.keys(), "unvisited list loop block")
    return result, recycled


def placements(tree, reuse):
    """Index recycled cells in output order, independent of the register numbering."""
    first_guard, _, (_, nonempty) = tree
    second_guard, (_, backedge), _ = nonempty
    same("empty and nonempty list tests", [("case", first_guard[1], 0), ("case", first_guard[1], 1)],
         [first_guard, second_guard])
    kind, links, _ = backedge
    check(kind == "next", "missing loop back-edge")
    order = {cell[1]: i for i, (cell, _) in enumerate(links)}
    check(len(order) == len(links), "duplicate linked cell")
    check(all(index in order for _, index in reuse), "reused cell is not a destination")
    return [(owner, order[index]) for owner, index in reuse]


def compare(case, proof):
    definition = proof["comparison"]["definition"]
    same("loop subject", case["name"], definition["id"][-1])
    same("loop ownership", proof["owned"], digest(definition))
    same("loop instructions", proof["batch"], digest(proof["comparison"]["batch"]))
    original, before = reference(case["expected"])
    measured, after = candidate(definition)
    same("tail loop decisions, ownership and destinations", original, measured)
    same("linked cell reuse", placements(original, before), placements(measured, after))
    return {"tailGraph": 1}
