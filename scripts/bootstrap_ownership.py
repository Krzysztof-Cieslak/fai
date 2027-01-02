"""Check ownership transfers while validating self-built compiler snapshots."""

from collections import Counter

from bootstrap_native import check


INCOMING = 0x7fff_ffff
RESET = 0x4000_0000


def owner_width(rep):
    """The tag/cursor is always raw. A group owns every preceding lane."""
    if rep in ("word", "option", "pointerOption", "result", "intState"):
        return 1
    if rep in ("int", "float"):
        return 0
    if isinstance(rep, list) and rep:
        args = rep[1:]
        check(all(type(n) is int for n in args), "invalid slot count")
        if rep[0] == "spread" and len(args) == 1 and 1 <= args[0] <= 8:
            return 0
        if rep[0] == "fields" and len(args) == 1 and 1 <= args[0] <= 8:
            return args[0]
        if rep[0] == "optionalFields" and len(args) == 1 and args[0] in (2, 3):
            return args[0]
        if (rep[0] == "result" and len(args) == 2 and max(args) >= 2
                and all(n == 0 or 2 <= n <= 7 for n in args)):
            return max(args)
    raise ValueError(f"unknown representation {rep!r}")


def field_class(ty):
    if ty[0] != "apply":
        return "dynamic"
    _, name, _ = ty
    if name in ("Bool", "Unit", "Char"):
        return "immediate"
    if name == "Int":
        return "int"
    if name.startswith("#") or name in ("*", "->", "String", "Bytes", "Array", "List",
                                         "Prelude.Option", "Prelude.Result"):
        return "uniform"
    return "dynamic"


def parameter_class(ty, boxed):
    if ty[0] != "apply":
        return "both"
    _, name, fields = ty
    if name in ("Bool", "Char", "Unit"):
        return "skip"
    if name in ("String", "Bytes", "->"):
        return "header"
    if name == "Array":
        [item] = fields
        return "arrayLeaf" if item[0] == "apply" and not item[2] and item[1] in (
            "Float", "Bool", "Char", "Unit") else "boxed"
    if name in boxed or name in ("Float", "Prelude.Result"):
        return "boxed"
    if name == "*" or name.startswith("#="):
        if not fields:
            return "tag"
        slots = list(map(field_class, fields))
        return "boxed" if len(slots) - slots.count("immediate") > 8 else ["fixed", *slots]
    if name.startswith("#+") and len(fields) > 1:
        return "boxed"
    return "tag"


def check_parameters(view, entry):
    """Reconstruct every entry's release policy from the physical type."""
    arity, ty, _, _ = view["signature"]
    args = []
    for _ in range(arity):
        check(ty[:2] == ["apply", "->"], "parameter outside the physical signature")
        arg, _, ty = ty[2]
        args.append(arg)
    params = entry["parameters"]
    types = dict(entry["registers"])
    split = len(params) - arity
    check(split >= 0 and all(types[i] == "int" for i in params[:split]), "invalid offset parameter")
    expected = [[slot, parameter_class(arg, view["boxed"])]
                for slot, arg in zip(params[split:], args, strict=True) if types[slot] == "word"]
    check(expected == entry["counts"], f"wrong release classification: expected {expected}")
    root = entry.get("tree")
    if root is not None:
        actual = dict(zip(params[split:], args, strict=True)).get(root)
        check(actual and actual[0] == "apply" and not actual[2] and actual in view["plain"],
              "tree cursor needs a resource-free physical input")
    # The shortcut can release the unvisited sibling before the predicate.
    # Recover the original input from the physical signature independently
    # of the uniform words used by the private loop.
    layout = entry.get("traversal")
    if isinstance(layout, list) and len(layout) == 4 and layout[0] == "return" and isinstance(layout[3], dict):
        plan = layout[3]
        check(isinstance(plan.get("points"), list) and isinstance(plan.get("tails", []), list),
              "invalid return schedule")
        handlers = {p["resume"] for p in plan["points"] if isinstance(p, dict)
                    and type(p.get("resume")) is int}
        tails = {row[0] for row in plan.get("tails", []) if isinstance(row, list)
                 and row and type(row[0]) is int}
        if any(b["label"] in handlers and b["exit"][0] == "branch" and tails.intersection(b["exit"][2:])
               for b in entry["blocks"]):
            check(args and args[-1] in view["plain"] and ty in (["apply", "Bool", []], ["apply", "Int", []]),
                  "conditional return needs a resource-free physical input and a Bool or Int result")


def payload(rep, tag):
    check(type(tag) is int and tag in (0, 1), "invalid result tag")
    if rep == "result":
        return "word"
    if isinstance(rep, list) and rep[:1] == ["optionalFields"]:
        check(tag == 1, "absent option has no payload")
        return ["fields", owner_width(rep)]
    check(isinstance(rep, list) and rep[0] == "result", "expected a split result")
    width = rep[1 + tag]
    return ["fields", width] if width else "word"


def group(op, args, result, types):
    """Verify payload widths separately from the block interpreter's owner counts."""
    if (op[0] == "native" and len(op[1]) > 1 and isinstance(op[1][1], list)
            and op[1][1][:1] == ["taggedInt"]):
        name, element, policy = op[1]
        inputs = ["word", "int", "int"] if name == "set" else ["word", "int"]
        check(element in (["taggedInt", "proven"], ["taggedInt", "shadow"])
              and name in {"get", "set", "pushReserved"}
              and policy in ({"proven", "shadow"} if name == "pushReserved" else {"checked", "proven", "shadow"})
              and [types[i] for i in args] == inputs
              and result == ("int" if name == "get" else "word"), "invalid tagged integer slot")
    elif op[0] == "native" and op[1][0] in {"equalAt", "equalIntAt"}:
        name, different, index, *proof = op[1]
        check(type(different) is bool and index in {"checked", "proven", "shadow"}
              and (proof in (["proven"], ["shadow"]) if name == "equalIntAt" else not proof)
              and [types[i] for i in args] == ["word", "int", "word"] and result == "word",
              "invalid array comparison")
    elif op[0] == "native" and op[1][0] in {"regexSliceParts", "textPairsParts"}:
        arity = 3 if op[1][0] == "regexSliceParts" else 2
        check(result == "result" and [types[i] for i in args] == ["word"] * arity,
              "native result requires uniform arguments and one owned payload")
    elif op[0] == "native" and op[1][0] in {"slice", "sliceOwned"}:
        check(result == "word" and [types[i] for i in args] == ["int", "int", "word"],
              "byte slices require raw bounds and a uniform buffer")
    elif op[0] == "native" and op[1][0] in {"textSlice", "textSliceOwned"}:
        check(result == "pointerOption" and [types[i] for i in args] == ["int", "int", "word"],
              "UTF-8 slices require raw bounds and a pointer option result")
    elif op[0] == "native" and op[1][0] in {"payloadBit", "payloadInt"}:
        check(result == "int" and [types[i] for i in args] == ["result"],
              "nested result inspection needs a scalar payload carrier")
    elif op[0] in {"apply", "applyBorrowed"}:
        check(args and result == "word" and all(types[i] == "word" for i in args),
              "application requires a uniform callee, arguments and result")
    elif op[0] in {"suspend", "openSuspension", "resume"}:
        check(len(op) >= 2 and isinstance(op[1], list) and len(op[1]) == 2
              and all(isinstance(s, str) and s for s in op[1])
              and result == "word" and all(types[i] == "word" for i in args),
              "suspension needs a named constructor and uniform slots")
        if op[0] == "suspend":
            check(len(op) == 4 and type(op[2]) is int and 0 <= op[2] <= 2047
                  and type(op[3]) is int and op[3] >= 0 and 1 <= len(args) <= 14,
                  "invalid compact suspension layout")
        elif op[0] == "resume":
            check(len(op) == 3 and type(op[2]) is bool and len(args) == 2, "invalid suspension call")
        else:
            check(len(op) == 2 and len(args) == 1, "invalid suspension binding")
    elif op[0] == "field":
        check(result in ("word", "float") and [types[i] for i in args] == ["word"],
              "field requires a boxed parent and a valid result")
    elif op[0] == "make":
        check(result == "word" and all(types[i] == "word" or (index < 64 and types[i] == "float")
                                       for index, i in enumerate(args)), "invalid constructor slots")
    elif op[0] == "pack":
        check(1 <= len(args) <= 8 and result == ["fields", len(args)] and all(types[i] == "word" for i in args),
              "owned fields must be uniform slots")
    elif op[0] == "part":
        [base] = args
        rep = types[base]
        check(result == "word" and isinstance(rep, list) and rep[0] == "fields"
              and type(op[1]) is int and 0 <= op[1] < rep[1], "invalid owned field projection")
    elif op[0] == "optionCast":
        [base] = args
        before = types[base]
        other = result if before == "pointerOption" else before
        check("pointerOption" in (before, result) and (other == "option" or (
            isinstance(other, list) and other[:1] == ["optionalFields"] and owner_width(other) in (2, 3))),
            "invalid option conversion")
    elif op[0] == "empty":
        split = isinstance(result, list) and result[:1] == ["optionalFields"]
        check(not args and (result in ("option", "pointerOption") or (split and owner_width(result) in (2, 3))),
              "invalid empty option")
    elif op[0] == "tagged":
        [arg] = args
        if result in ("option", "pointerOption"):
            check(op == ["tagged", 1] and types[arg] == "word", "invalid option payload")
        else:
            check(payload(result, op[1]) == types[arg], "wrong result payload layout")
    elif op[0] == "unpack":
        [base] = args
        check(payload(types[base], op[1]) == result, "wrong extracted payload layout")
    elif op[0] == "payload":
        [base] = args
        check(types[base] in ("option", "pointerOption", "intState", "result") and result == "word",
              "invalid scalar payload layout")


def access(op, args, calls):
    """Which operands must still have their original owner at the end of this operation?"""
    name = op[0]
    if name == "call":
        return calls[tuple(op[1])]["borrowed"]
    if name == "intrinsic":
        return op[1][4] if op[1][0] == "primitive" else [False] * len(args)
    if name == "native":
        if op[1][0] in {"slice", "textSlice"}:
            return [False, False, True]
        if op[1][0] == "regexSliceParts":
            return [True, False, False]
        if op[1][0] == "findBytes":
            return [True, True, False, False]
        if op[1][0] == "spanBytes":
            return [True, False, False, True]
        if op[1][0] in {"textByte", "textEnd", "textClass"}:
            return [True] + [False] * (len(args) - 1)
        return [op[1][0] in {"length", "byteLength", "textLength", "get", "takeSlot", "byte",
                             "equalAt", "equalIntAt",
                             "payloadBit", "payloadInt",
                             "immediateCompare", "structural", "rawOrder", "hash"}] * len(args)
    if name == "pair":
        return [True, False]
    if name == "applyBorrowed":
        return [True] + [False] * (len(args) - 1)
    if name == "resume":
        return [op[2], False]
    if name in {"tagged", "payload", "encode", "decode", "optionCast", "closure", "apply", "make", "pack", "unpack",
                "update", "updateAt", "suspend", "openSuspension"}:
        return [False] * len(args)
    check(name in {"literal", "immediate", "text", "box", "unbox", "empty", "first",
                   "arithmetic", "compare", "negate", "bundle", "component", "tag", "field",
                   "fieldAt", "global", "foreign", "part"}, f"unknown ownership operation: {name}")
    return [True] * len(args)


def token_id(value):
    if value == "incoming":
        return INCOMING
    check(type(value) is int and 0 <= value < INCOMING - RESET, "invalid reuse token identity")
    return RESET + value


def storage(block):
    entries = block["storage"]
    check(isinstance(entries, list) and len(entries) <= 3, "invalid storage slot count")
    tokens = {}
    for key, width in entries:
        check(type(width) is int and width > 0, "invalid incoming token size")
        index = token_id(key)
        check(index not in tokens, "duplicate storage slot")
        tokens[index] = width
    return tokens


def inherited_width(blocks, block, owner):
    """Only an uninterrupted chain of unique branch predecessors proves a projection."""
    for _ in range(8):
        label = block["label"]
        if label == 0 or owner not in block["inherited"]:
            break
        sources = [b for b in blocks.values() for target in
                   (b["exit"][2:] if b["exit"][0] == "branch" else
                    b["exit"][1:2] if b["exit"][0] == "jump" else [])
                   if target == label]
        if len(sources) != 1 or sources[0]["exit"][0] != "branch":
            break
        block = sources[0]
        widths = {s[3][2] for s in block["steps"] if s[0] == "eval" and s[3][0] == "field" and s[4] == [owner]}
        if widths:
            check(len(widths) == 1 and min(widths) > 0, "inconsistent inherited projection")
            return next(iter(widths))
    raise ValueError("reset needs a distinct projected owner")


def steps(block, types, tracked, calls, tokens, blocks=None):
    widths = {}
    for step in block["steps"]:
        kind, reg = step[:2]
        if kind in {"dup", "drop"}:
            check(reg in tracked, f"{kind} of raw or missing register")
            yield {kind: reg}
        elif kind == "reset":
            token = token_id(reg)
            if reg not in widths and blocks is not None:
                widths[reg] = inherited_width(blocks, block, reg)
            check(reg in widths and token not in tokens, "reset needs a distinct projected owner")
            tokens[token] = widths.pop(reg)
            yield {"reset": [reg, token]}
        else:
            check(kind == "eval", f"unknown ownership action {kind}")
            _, _, _, op, args, token = step
            group(op, args, types[reg], types)
            if op[0] == "field":
                check(0 <= op[1] < op[2], "field outside its known layout")
                check(widths.setdefault(args[0], op[2]) == op[2], "inconsistent projection widths")
            if op[0] == "call":
                sig = calls[tuple(op[1])]
                check([types[arg] for arg in args] == sig["arguments"] and types[reg] == sig["result"],
                      "direct call disagrees with the callee layout")
            if token is not None:
                token = token_id(token)
                check(op[0] in {"make", "call", "suspend"}, "unexpected reuse token consumer")
                if op[0] == "call":
                    width = calls[tuple(op[1])]["reuse"]
                else:
                    width = len(args) + int(op[0] == "suspend")
                check(width and width == tokens.pop(token, None), "invalid or mismatched reuse token")
            mask = access(op, args, calls)
            uses = [[reg, loan] for reg, loan in zip(args, mask, strict=True) if reg in tracked]
            yield {"eval": {"result": reg, "raw": reg not in tracked, "operands": uses, "reuse": token}}


def suspensions(owned):
    """Check the constructor, lifted parameter and complete environment against the snapshot."""
    targets = {tuple(key): value for key, value in owned["targets"]}
    lifted = dict(owned["lambdas"])
    check(len(lifted) == len(owned["lambdas"]), "duplicate lifted entry")
    functions = [owned["entry"], *lifted.values()]
    if "alternate" in owned:
        functions.append(owned["alternate"])
    for fn in functions:
        for block in fn["blocks"]:
            for step in block["steps"]:
                if step[0] != "eval" or step[3][0] not in {"suspend", "openSuspension", "resume"}:
                    continue
                _, _, _, op, args, _ = step
                target = targets.get(tuple(op[1]))
                check(target and target[0] == "constructor" and len(target) == 8,
                      "missing suspension constructor")
                _, head, family, scheme, _, hidden, eligible, visibility = target
                match scheme:
                    case ["apply", "->", [["apply", "->", [["apply", "Unit", []], _, _]], _, _]]:
                        unary = True
                    case _:
                        unary = False
                check(unary and len(head) == 3 and head[0] == op[1] and head[2] == 1
                      and type(head[1]) is int and 0 <= head[1] <= 2047
                      and head in family and eligible is True and (hidden is True or visibility == "private"),
                      "unproved suspension constructor")
                if op[0] == "suspend":
                    body = lifted.get(op[3])
                    registers = dict(body["registers"]) if body else {}
                    check(head[1] == op[2] and body and body["id"] == op[3]
                          and len(body["captures"]) == len(args) and body["signature"]["arguments"] == ["word"]
                          and body["signature"]["result"] == "word"
                          and all(registers.get(i) == "word" for i in body["captures"]),
                          "suspension disagrees with its lifted entry")


def destinations(block, types):
    """Check write authority separately from normal reference-count transfers."""
    _, holes, args = block["exit"]
    slots = dict(holes)
    check(slots and len(slots) == len(holes) and not slots.keys() & set(args),
          "a recursive construction must transfer distinct cells")
    empty, ready = set(), set()
    for step in block["steps"]:
        if step[0] != "eval":
            check(step[1] not in slots, "recursive cell has a second owner or release")
            continue
        _, reg, _, op, inputs, _ = step
        check(not slots.keys() & set(inputs), "recursive cell escaped before linking")
        if op == ["immediate", 1]:
            empty.add(reg)
        if reg in slots:
            index = slots[reg]
            check(op[0] == "make" and 0 <= op[1] <= 2047 and len(inputs) <= 15
                  and type(index) is int and 0 <= index < len(inputs)
                  and types[reg] == types[inputs[index]] == "word" and inputs[index] in empty
                  and all(types[i] in ("word", "float") for i in inputs),
                  "invalid recursive field or layout")
            ready.add(reg)
    check(ready == slots.keys(), "recursive cell was not constructed in this block")
    return [cell for cell, _ in holes]


def cursor_aliases(fn, types, blocks, loans):
    cursors = set(fn["cursors"])
    tree = fn.get("tree")
    layout = fn.get("traversal")
    if layout and layout[0] == "return":
        _, _, up, plan = layout
        required = set()
        for i, reg in enumerate(fn["parameters"][:-1]):
            if reg in loans and types[reg] == "word":
                check(not plan["callback"], "a consuming callback cannot be a cursor loan")
                required.add(reg)
                required.update(blocks[label]["params"][i] for label in [up, *plan["entries"]])
        check(tree is None and cursors == required, "invalid invariant return loans")
        for block in blocks.values():
            exit = block["exit"]
            if exit[0] == "jump":
                target = blocks[exit[1]]["params"]
                check([i in cursors for i in exit[2]] == [i in cursors for i in target],
                      "return jump changes an invariant loan")
        return cursors
    if not cursors:
        check(tree is None, "tree root without descendant loans")
        return set()
    roots = cursors & set(fn["parameters"])
    check(len(roots) == 1 and roots <= loans and not fn["captures"]
          and all(types[i] == "word" for i in cursors), "cursor requires a single borrowed root")
    check(tree is None or roots == {tree}, "unexpected tree cursor root")
    fields = dict(fn.get("projections", []))
    known = set(roots)
    for block in blocks.values():
        check(not (set(block["params"]) & cursors - known), "unproven incoming cursor")
        for step in block["steps"]:
            if step[0] != "eval" or step[1] not in cursors:
                continue
            if tree is None:
                check(step[3] == ["field", 1, 2], "a borrowed cursor must be a list tail")
            else:
                check(step[3][0] == "field" and step[1] in fields, "unproved tree projection")
            check(len(step[4]) == 1 and step[4][0] in known, "unrelated cursor owner")
            known.add(step[1])
        exit = block["exit"]
        if exit[0] == "jump":
            for source, dest in zip(exit[2], blocks[exit[1]]["params"], strict=True):
                check((source in known) == (dest in cursors), "jump changes a cursor loan")
                if source in known:
                    known.add(dest)
    check(known == cursors, "unproven cursor")
    return cursors


def result_source(sig):
    """A borrowed return always comes from one borrowed word in the input."""
    i = sig["borrowedFrom"]
    check(type(i) is int and 0 <= i < len(sig["arguments"]) == len(sig["borrowed"])
          and sig["arguments"][i] == "word" and sig["borrowed"][i] is True
          and sig["result"] == "word" and sig["reuse"] is None and "offersLoan" not in sig,
          "invalid borrowed result source")
    return i


def check_result_entry(key, sig, calls):
    scope, name = key
    index = result_source(sig)
    suffix = f"$borrowed{index}"
    ordinary = dict(sig, offersLoan=index)
    del ordinary["borrowedFrom"]
    check(name.endswith(suffix) and calls.get((scope, name.removesuffix(suffix))) == ordinary,
          "borrowed result entry disagrees with the ordinary call")
    return index


def slot_aliases(fn, types, blocks, loans, calls):
    """Follow actual slot loads and check the ultimate owner at each inspection.

    The block interpreter verifies the linear counts. It cannot infer from
    those counts alone whether a borrowed word still refers to live storage.
    """
    peeks = dict(fn.get("peeks", []))
    if not peeks and "borrowedFrom" not in fn["signature"] and not any(
            "borrowedFrom" in sig for sig in calls.values()):
        return set()
    fields = dict(fn.get("projections", []))
    check(len(fields) == len(fn.get("projections", [])) and all(type(b) is bool for b in fields.values()),
          "invalid field evidence")
    check(len(peeks) == len(fn.get("peeks", [])) and not (peeks and fn["cursors"])
          and all(slot not in loans and root not in peeks and types[slot] == types[root] == "word"
                  for slot, root in peeks.items()), "invalid borrowed slot map")
    found = set()
    direct = {}
    for block in blocks.values():
        check(peeks.keys().isdisjoint(block["params"]), "a block argument cannot introduce a slot loan")
        entered = block["params"] + block["inherited"]
        counts = Counter(reg for reg in entered if reg not in loans and reg not in peeks)

        def verify(reg):
            if reg in peeks:
                owner = peeks[reg]
                check(owner in loans or counts[owner] > 0, "borrowed slot outlives its owner")

        for reg in block["inherited"]:
            verify(reg)
        for step in block["steps"]:
            kind, reg = step[:2]
            if kind != "eval":
                check(reg not in peeks, "count operation on a borrowed slot")
                counts[reg] += 1 if kind == "dup" else -1
                continue
            op, args = step[3:5]
            source = None
            if op[0] in {"call", "global"}:
                key = tuple(op[1])
                sig = calls.get(key, {})
                if "borrowedFrom" in sig:
                    index = check_result_entry(key, sig, calls)
                    check(op[0] == "call" and index < len(args) and reg in peeks,
                          "borrowed call requires a tracked loan")
                    source = args[index]
            if op[0] == "unbox":
                check(peeks.keys().isdisjoint(args), "a borrowed slot cannot be unboxed")
            for operand, read in zip(args, access(op, args, calls), strict=True):
                verify(operand)
                if not read:
                    check(operand not in peeks, "transferred a borrowed slot")
                    counts[operand] -= 1
            for operand in args:
                verify(operand)
            if reg in peeks:
                array = op[0] == "native" and op[1][:2] == ["get", "uniform"] and len(args) == 2
                field = op[0] == "field" and reg in fields and len(args) == 1
                if array or field:
                    source = args[0]
                check(reg not in found and source is not None and peeks[reg] == peeks.get(source, source),
                      "missing uniform slot or incorrect ultimate owner")
                verify(reg)
                found.add(reg)
                if field and step[-1] is None and dict(fn.get("compactFields", [])).get(reg) == "uniform":
                    direct[reg] = args[0]
            elif owner_width(types[reg]):
                counts[reg] += 1
        exit = block["exit"]
        if exit[0] == "branch":
            verify(exit[1])
            check(peeks.keys().isdisjoint(block["yes"] + block["no"]), "branch releases a borrowed slot")
        elif exit[0] == "recur":
            for param, arg, lent in zip(fn["parameters"], exit[1], fn["signature"]["borrowed"], strict=True):
                if arg in peeks:
                    verify(arg)
                    check(lent and param in loans and peeks[arg] == param and direct.get(arg) == param,
                          "loop slot must descend from its own borrowed parameter")
        elif exit[0] == "return" and "borrowedFrom" in fn["signature"]:
            owner = fn["parameters"][result_source(fn["signature"])]
            check(peeks.get(exit[1]) == owner, "returned loan has the wrong owner")
            verify(exit[1])
        elif exit[0] != "trap":
            outgoing = exit[1:] if exit[0] == "return" else exit[-1]
            check(peeks.keys().isdisjoint(outgoing), "borrowed slot escaped its lifetime")
    check(found == peeks.keys(), "missing borrowed slot definition")
    return found


def slot_operations(fn):
    return [s for b in fn["blocks"] for s in b["steps"] if
            s[0] == "eval" and s[3][0] == "native" and s[3][1][0] in {"takeSlot", "putSlot"}]


def exclusive_calls(fn):
    """Identify generated calls receiving the only use of a fresh private array."""
    used, unique, called = Counter(), set(), {}
    for block in fn["blocks"]:
        for step in block["steps"]:
            if step[0] != "eval":
                used[step[1]] += 1
                continue
            _, reg, _, op, args, _ = step
            used.update(args)
            if op == ["native", ["unique"]]:
                unique.add(reg)
            if op[0] == "call" and "$loop$" in op[1][1] and len(args) >= 4:
                name = ".".join(op[1])
                called[name] = args[3] if name not in called else None
        exit = block["exit"]
        if exit[0] in {"return", "branch"}:
            used[exit[1]] += 1
        elif exit[0] in {"jump", "link", "recur"}:
            used.update(exit[-1])
        used.update(block.get("yes", []))
        used.update(block.get("no", []))
    return {name for name, source in called.items() if source in unique and used[source] == 1}


def moves(fn, types, blocks, loans):
    """Check slot identity on all paths independently of ordinary reference counts."""
    def transfer(step):
        return (step[0] == "eval" and step[3][0] == "native"
                and step[3][1][0] in {"takeSlot", "putSlot"})

    if not slot_operations(fn):
        return
    parameters = fn["parameters"]
    check(fn["id"] == -1 and len(parameters) >= 4 and not fn["captures"], "invalid map loop")
    cursor, buffer = parameters[0], parameters[3]
    check(types[cursor] == "int" and types[buffer] == "word" and buffer not in loans,
          "a moved slot needs an owned buffer")
    states = {0: None}
    complete = False
    for label, block in blocks.items():
        check(label in states, "unproven slot state")
        state = states[label]
        held = {buffer}
        if type(state) is int:
            held.add(state)
        for step in block["steps"]:
            if transfer(step):
                kind, element, mode = step[3][1]
                args = step[4]
                check(args[:2] == [buffer, cursor] and step[-1] is None,
                      "changed buffer or index in a slot transfer")
                rep = {"int": "int", "float": "float", "immediate": "word",
                       "uniform": "word", "dynamic": "word"}[element]
                check(mode in {"shadow", "proven", "checked"}, "unknown array guard")
                if kind == "takeSlot":
                    check(state is None and len(args) == 2 and types[step[1]] == rep, "invalid slot take")
                    state = element, mode
                else:
                    check(state == (element, mode) and len(args) == 3 and types[args[2]] == rep
                          and args[2] != buffer and types[step[1]] == "word", "invalid slot restore")
                    state = step[1]
                    held.add(state)
            else:
                uses = step[4] if step[0] == "eval" else [step[1]]
                check(held.isdisjoint(uses), "exposed private array during map")
        exit = block["exit"]
        match exit[0]:
            case "return":
                check(state is None and exit[1] == buffer, "returned incomplete map")
            case "recur":
                check(type(state) is int and exit[1][3] == state
                      and [i for i in exit[1] if i in held] == [state], "unrestored map back-edge")
                complete = True
            case "jump" | "branch":
                uses = exit[2] if exit[0] == "jump" else [exit[1]]
                check(held.isdisjoint(uses), "exposed map buffer on an edge")
                for target in (exit[1:2] if exit[0] == "jump" else exit[2:]):
                    check(states.setdefault(target, state) == state, "incompatible slot states at join")
            case _:
                check(exit == ["trap"], "unexpected map exit")
    check(complete, "map lacks a complete iteration")


def predecessors(blocks):
    incoming = {}
    for label, block in blocks.items():
        end = block["exit"]
        targets = end[2:] if end[0] == "branch" else end[1:2] if end[0] == "jump" else []
        for target in targets:
            incoming.setdefault(target, []).append(label)
    return incoming


def payload_guards(blocks):
    """Reconstruct the successful low-bit test before a borrowed payload load."""
    reads = [(label, step[4]) for label, block in blocks.items() for step in block["steps"]
             if step[0] == "eval" and step[3] == ["native", ["payloadInt"]]]
    if not reads:
        return
    incoming = predecessors(blocks)
    for label, operands in reads:
        [owner] = operands
        parents = incoming.get(label, [])
        check(label and owner in blocks[label]["inherited"] and len(parents) == 1,
              "unguarded result payload entry")
        parent = blocks[parents[0]]
        edge = parent["exit"]
        check(edge[0] == "branch" and edge[2] == label and len(parent["steps"]) >= 3,
              "unexpected payload edge")
        bit, zero, test = parent["steps"][-3:]
        check(all(s[0] == "eval" and s[5] is None for s in (bit, zero, test))
              and bit[3:5] == [["native", ["payloadBit"]], [owner]]
              and zero[3:5] == [["literal", 0], []]
              and test[3:5] == [["compare", "="], [zero[1], bit[1]]] and edge[1] == test[1],
              "invalid nested payload discriminator")


def compact_fields(fn, types, blocks):
    """Validate constant-offset field loads against physical storage and known parameter slots."""
    items = fn.get("compactFields", [])
    if not items:
        return
    direct = dict(items)
    check(len(direct) == len(items) and all(type(reg) is int and types.get(reg) == "word"
                                            and kind in ("int", "immediate", "uniform")
                                            for reg, kind in items), "invalid compact field evidence")
    counts = dict(fn.get("counts", []))
    # The original register metadata can include discarded projections.
    # Every live definition with this metadata must still be a field load.
    for block in blocks.values():
        check(direct.keys().isdisjoint(block["params"]), "compact field used as a block parameter")
        for step in block["steps"]:
            if step[0] != "eval" or step[1] not in direct:
                continue
            op, inputs = step[3:5]
            check(len(op) == 3 and op[0] == "field" and len(inputs) == 1
                  and types.get(inputs[0]) == "word" and type(op[1]) is int
                  and type(op[2]) is int and 0 <= op[1] < op[2] <= 8, "invalid compact field load")
            parent = counts.get(inputs[0])
            if isinstance(parent, list) and parent[0] == "fixed":
                check(len(parent) == op[2] + 1 and parent[op[1] + 1] in ("dynamic", direct[step[1]]),
                      "compact field disagrees with parameter layout")


def traversal_paths(paths):
    """Expand the compact schedule to one entry per private constructor tag."""
    check(isinstance(paths, list) and 0 < len(paths) <= 16, "invalid traversal paths")
    stages = {}
    for path in paths:
        check(isinstance(path, list) and len(path) == 4, "invalid traversal path")
        tag, width, children, shell = path
        check(type(tag) is int and 0 <= tag <= 2047 and type(width) is int and 0 < width <= 8
              and isinstance(children, list) and 0 < len(children) <= width
              and all(type(i) is int and 0 <= i < width for i in children)
              and children == sorted(set(children)), "invalid traversal slots")
        if shell is not None:
            check(isinstance(shell, list) and len(shell) == 3 and all(type(i) is int for i in shell)
                  and 0 <= shell[0] <= 2047 and 0 <= shell[2] < shell[1] <= 8, "invalid outer cell")
        for index in range(len(children)):
            stages[len(stages) + 1] = (path, index)
    check(len(stages) <= 16, "oversized traversal")
    return stages


def callback_guard(blocks, definitions, incoming, label, carry, f, count):
    """Find the zero test whose two arms forward Unit and the original callback."""
    edges = incoming.get(label, [])
    if len(edges) != 2 or blocks[label].get("params") != [carry]:
        return None
    checks = incoming.get(edges[0], [])
    if len(checks) != 1 or incoming.get(edges[1]) != checks:
        return None
    [guard] = checks
    branch = blocks[guard]["exit"]
    if branch[0] != "branch" or sorted(branch[2:]) != sorted(edges):
        return None
    defs = definitions[guard]
    op, args = defs.get(branch[1], ([], []))
    last, more = branch[2:]
    final = blocks[last]["exit"]
    if (op == ["compare", "="] and len(args) == 2 and args[1] == count
            and defs.get(args[0]) == [["literal", 0], []]
            and final[:2] == ["jump", label] and len(final[2]) == 1
            and definitions[last].get(final[2][0]) == [["immediate", 1], []]
            and blocks[more]["exit"] == ["jump", label, [f]]):
        return guard
    return None


def shift(defs, target, source, delta):
    if delta == 0:
        return target == source
    op, args = defs.get(target, ([], []))
    return (op == ["arithmetic", "+"] and len(args) == 2 and args[0] == source
            and defs.get(args[1]) == [["literal", delta], []])


def traversal_handlers(kind, blocks, definitions, incoming, up, frame, result, count):
    """Follow the private tag dispatch in order and rule out alternate entrances."""
    tags = [reg for reg, item in definitions[up].items() if item == [["tag", ["mixed"]], [frame]]]
    check(len(tags) == 1, f"invalid {kind} tag read")

    def cases(label, expected):
        check(label in blocks, f"missing {kind} case")
        end = blocks[label]["exit"]
        check(end[0] == "branch", f"missing {kind} dispatch")
        defs = definitions[label]
        op, args = defs.get(end[1], ([], []))
        check(op == ["compare", "="] and len(args) == 2 and args[1] == tags[0]
              and defs.get(args[0]) == [["literal", expected], []]
              and len(end) == 4, f"invalid {kind} dispatch")
        check(all(incoming.get(dest) == [label] for dest in end[2:]), f"unguarded {kind} dispatch")
        return end[2:]

    done, branch = cases(up, 0)
    check(done in blocks and blocks[done]["exit"] == ["return", result], f"invalid {kind} result")
    handlers = {}
    for state in range(1, count + 1):
        here, branch = cases(branch, state) if state < count else (branch, None)
        check(here in blocks and here not in handlers, f"repeated or missing {kind} handler")
        handlers[here] = state
    return done, handlers


def fold_traversal(fn, types, blocks, down, up, paths):
    """Check pushes, sparse transfers, and the depth used to index temporary storage."""
    check(len(fn["parameters"]) == 3 and isinstance(paths, list) and 0 < len(paths) <= 8,
          "invalid fold schedule")
    for label, words in ((down, 4), (up, 3)):
        block = blocks[label]
        check(not block["inherited"] and not set(block["params"]).intersection(fn["loans"])
              and [types.get(i) for i in block["params"]] == ["word"] * words + ["int"],
              "invalid fold header")
    f, acc, root, parent, depth = blocks[down]["params"]
    callback, result, frame, level = blocks[up]["params"]
    private = {parent, frame}
    definitions = {label: {s[1]: s[3:5] for s in b["steps"] if s[0] == "eval"}
                   for label, b in blocks.items()}
    incoming = predecessors(blocks)

    def handoff(label, carry, value, calls):
        if not calls:
            return carry == f and value == acc
        return (len(calls) == 1 and calls[0][0] == value and calls[0][1][:1] == [f]
                and acc in calls[0][1][1:]
                and callback_guard(blocks, definitions, incoming, label, carry, f, depth) is not None)

    done, resumes = traversal_handlers("fold", blocks, definitions, incoming, up, frame, result, len(paths))
    for path in paths:
        check(isinstance(path, list) and len(path) == 4, "invalid fold path")
        tag, width, children, shell = path
        check(type(tag) is int and 0 <= tag <= 2047 and type(width) is int and 2 <= width <= 8
              and isinstance(children, list) and len(children) == 2
              and all(type(i) is int and 0 <= i < width for i in children)
              and children[0] != children[1] and shell is None, "invalid fold slots")

    builds, opens = {}, {}
    for label, block in blocks.items():
        end, defs = block["exit"], definitions[label]
        calls = [(reg, args) for reg, (op, args) in defs.items()
                 if op[0] in ("apply", "applyBorrowed")]
        check(not any(s[0] in ("reset", "dup") and s[1] in private for s in block["steps"]),
              "fold context duplicated or reset")
        for op, operands in defs.values():
            if private.intersection(operands):
                check((op == ["tag", ["mixed"]] and label == up and operands == [frame])
                      or (op[0] == "field" and label in resumes and operands == [frame])
                      or (op[0] == "make" and frame not in operands), "fold link escaped")
        if label == 0:
            check(end[0:2] == ["jump", down] and len(end[2]) == 5 and end[2][:3] == fn["parameters"]
                  and defs.get(end[2][3]) == [["immediate", 1], []]
                  and defs.get(end[2][4]) == [["literal", 0], []], "invalid initial fold depth")
        elif end[0:2] == ["jump", up]:
            check(len(end[2]) == 4 and end[2][2:] == [parent, depth]
                  and not private.intersection(end[2][:2]), "fold leaf changed the pending path")
            check(handoff(label, end[2][0], end[2][1], calls), "invalid fold callback handoff")
        elif end[0:2] == ["jump", down]:
            check(len(end[2]) == 5 and not private.intersection(end[2]), "invalid fold jump")
            callee, initial, child, link, count = end[2]
            if label in resumes:
                state = resumes[label]
                _, width, (a, b), _ = paths[state - 1]
                check(callee == callback and shift(defs, count, level, -1), "invalid fold pop depth")
                reads = {}
                for step in block["steps"]:
                    if step[:2] == ["drop", frame]:
                        break
                    check(step[0] == "eval" and step[3][0] == "field" and step[3][2] == width
                          and step[4] == [frame] and max(reads, default=-1) < step[3][1] < width
                          and step[1] not in fn["loans"], "invalid fold projection")
                    reads[step[3][1]] = step[1]
                else:
                    check(False, "fold did not release the pending cell")
                check(reads.get(a) == link and reads.get(b) == child, "invalid fold return link")
                payload = [reg for i, reg in reads.items() if i not in (a, b)]
                check((not calls and not payload and initial == result)
                      or (len(calls) == 1 and calls[0][0] == initial and calls[0][1][:1] == [callback]
                          and sorted(calls[0][1][1:]) == sorted([result, *payload])),
                      "invalid fold accumulator")
                opens[state] = set(reads)
            else:
                op, fields = defs.get(link, ([], []))
                check(len(op) == 2 and op[0] == "make" and type(op[1]) is int
                      and 1 <= op[1] <= len(paths) and op[1] not in builds, "invalid fold tag")
                state = op[1]
                _, width, (a, b), _ = paths[state - 1]
                check(len(fields) == width and fields[a] == parent and callee == f and initial == acc
                      and shift(defs, count, depth, 1), "invalid fold push")
                active = set()
                for i, slot in enumerate(fields):
                    field = child if i == a else slot
                    if defs.get(field) == [["field", i, width], [root]]:
                        active.add(i)
                    else:
                        check(i not in (a, b) and defs.get(field) == [["immediate", 1], []],
                              "invalid fold padding")
                reads = [reg for reg, (op, args) in defs.items() if op[0] == "field" and args == [root]]
                check(len(reads) == len(active) and not set(reads).intersection(fn["loans"]),
                      "invalid fold input projections")
                builds[state] = active
        else:
            check(end[0] in ("branch", "trap") or (label == done and end[0] == "return")
                  or (end[0] == "jump" and not private.intersection(end[2])), "invalid fold exit")
    check(len(builds) == len(paths) and builds == opens, "fold lost a saved field")


def map_flow(blocks, definitions, down, up, n, stages, returns):
    """Pair each map transition with the corresponding guard and pending call count."""
    incoming = predecessors(blocks)
    start, resume = blocks[down]["params"], blocks[up]["params"]
    counted = len(start) == n + 2
    check(not counted or n == 2, "map counter without a callback")
    result, frame = resume[n - 1:n + 1]
    done, handlers = traversal_handlers("map", blocks, definitions, incoming, up, frame, result, len(stages))
    by_tag = {tag: label for label, tag in handlers.items()}
    check(blocks[0]["exit"][:2] == ["jump", down], "invalid initial map entry")
    assigned = set()
    for label, block in blocks.items():
        end, defs = block["exit"], definitions[label]
        if end[0] == "return":
            check(label == done, "unguarded map result")
        if end[0] != "jump" or end[1] not in (up, down):
            continue
        args = end[2]
        check(len(args) == len(start), "invalid map jump width")
        if label == 0:
            check(not counted or defs.get(args[-1]) == [["literal", 0], []], "invalid initial map count")
            continue
        if end[1] == down:
            tag = defs[args[n]][0][1]
            (_, _, children, _), index = stages[tag]
            source = resume if index else start
        else:
            source = resume if label in returns else start
        calls = [operands for op, operands in defs.values() if op[0] in ("apply", "applyBorrowed")]
        check(all(n == 2 and operands[:1] == source[:1] for operands in calls), "invalid map callback")
        guard = label
        if end[1] == up and calls:
            guard = callback_guard(blocks, definitions, incoming, label, args[0], source[0], args[-1])
            check(counted and guard is not None, "invalid map callback handoff")
        else:
            check(n == 1 or args[0] == source[0], "invalid map callback transfer")

        if end[1] == down and not index:
            last = by_tag[tag + len(children) - 1]
            # The final handler branches only for a group of postorder calls.
            extra = len(children) - 1 + int(blocks[last]["exit"][0] == "branch")
            check(not counted or shift(defs, args[-1], start[-1], extra), "invalid map push")
        elif end[1] == down:
            check(handlers.get(label) == tag - 1, "incorrect map handler for a sibling")
            check(not counted or shift(defs, args[-1], resume[-1], -1), "invalid map descent")
            assigned.add(label)
        elif label in returns:
            check(handlers.get(guard) in returns[label], "incorrect map handler for a completed node")
            delta = -1 if calls else 0
            check(not counted or shift(definitions[guard], args[-1], resume[-1], delta),
                  "invalid map completion count")
            assigned.add(guard)
        else:
            check(not counted or args[-1] == start[-1], "map leaf changed the pending count")
    check(assigned == handlers.keys(), "missing map handler")


def return_traversal(fn, types, blocks, down, up, plan):
    """Reconstruct private links and match the stores at each call with its actual handler."""
    check(isinstance(plan, dict) and isinstance(plan.get("entries"), list)
          and isinstance(plan.get("points"), list), "invalid return schedule")
    entries, points = plan["entries"], plan["points"]
    check(1 <= len(entries) <= 4 and all(type(i) is int and i > 0 and i in blocks for i in entries)
          and len(set(entries)) == len(entries) and down in entries and up not in entries
          and 1 <= len(points) <= 16, "invalid return headers")
    loans, compact = set(fn["loans"]), dict(fn.get("compactFields", []))
    args = fn["signature"]["arguments"]
    check(args and args[-1] == "word", "missing return cursor")
    callback = plan.get("callback")
    check(type(callback) is bool and (not callback or args == ["word", "word"]),
          "invalid return callback")
    summing = plan.get("summing", False)
    check(type(summing) is bool and (not summing or (
        not callback and len(entries) == 1 and fn["signature"]["result"] == "int")),
        "invalid additive return")
    tails = plan.get("tails", [])
    check(isinstance(tails, list) and all(isinstance(row, list) and len(row) == 3
          and all(type(i) is int for i in row) for row in tails), "invalid return tail table")
    transfers = {source: (target, child) for source, target, child in tails}
    check(len(transfers) == len(tails), "duplicated return tail")
    leading = [*args[:-1], "int"] if callback else args[:-1]
    descent = [*leading, "int"] if summing else leading
    for label in [up, *entries]:
        block = blocks[label]
        actual = [types.get(i) for i in block["params"]]
        expected = fn["signature"]["result"] if label == up else "word"
        prefix = leading if label == up else descent
        check(not block["inherited"] and not (loans - set(fn.get("cursors", []))).intersection(block["params"])
              and actual == [*prefix, expected, "word"], "invalid return header")
    result, frame = blocks[up]["params"][-2:]
    definitions = {label: {s[1]: s[3:5] for s in b["steps"] if s[0] == "eval"}
                   for label, b in blocks.items()}
    registers = [i for block in blocks.values() for i in block.get("params", [])]
    registers.extend(s[1] for block in blocks.values() for s in block["steps"] if s[0] == "eval")
    check(len(set(registers)) == len(registers), "repeated return register")
    incoming = predecessors(blocks)
    done, handlers = traversal_handlers("return", blocks, definitions, incoming,
                                        up, frame, result, len(points))
    private = {blocks[label]["params"][-1] for label in [up, *entries]}
    writes, loads, pushes, opened, restores = set(), set(), {}, {}, {}
    size = 0
    for tag, point in enumerate(points, 1):
        check(isinstance(point, dict) and all(type(point.get(key)) is int
              for key in ("push", "resume", "child", "target")), "invalid return point")
        check(type(point.get("needsCallback")) is bool and (callback or not point["needsCallback"]),
              "unexpected callback demand")
        push, pop = point["push"], point["resume"]
        check(push in blocks and push not in pushes and handlers.get(pop) == tag
              and point["target"] in entries, "misdirected return point")
        cells, saved = point.get("cells"), point.get("saved")
        for pairs in (cells, saved):
            check(isinstance(pairs, list) and all(isinstance(p, list) and len(p) == 2
                  and all(type(i) is int for i in p) for p in pairs)
                  and len(dict(pairs)) == len(pairs), "invalid return bindings")
        check(1 <= len(cells) <= 4 and len({i for _, i in saved}) == len(saved)
              and all(types.get(source) == "word" and source not in loans and 1 <= width <= 8
                      for source, width in cells), "invalid return cells")
        size += sum(width for _, width in cells)
        end = blocks[push]["exit"]
        check(end[:2] == ["jump", point["target"]] and len(end[2]) == len(descent) + 2
              and end[2][-2] == point["child"], "invalid return descent")
        check(not summing or pop in transfers, "additive return must resume in tail position")
        cell, owner, offset, rows = end[2][-1], frame, 0, []
        stores, reads = definitions[push], definitions[pop]
        for _, width in cells:
            rows.append([owner, width])
            op, fields = stores.get(cell, (None, []))
            check(op == ["make", tag] and len(fields) == width and types.get(cell) == "word"
                  and cell not in loans, "invalid private constructor")
            writes.add((push, cell))
            private.add(cell)
            links = [i for i, value in reads.items() if value == [["field", 0, width], [owner]]]
            check(len(links) == 1 and compact.get(links[0]) == "uniform" and links[0] not in loans,
                  "invalid private parent load")
            link = links[0]
            loads.add((pop, link))
            private.add(link)
            for index, stored in enumerate(fields[1:], 1):
                if offset >= len(saved):
                    check(stores.get(stored) == [["immediate", 1], []], "invalid return padding")
                    continue
                source, dest = saved[offset]
                offset += 1
                kind = types.get(source)
                check(kind in ("word", "int", "float") and types.get(dest) == kind,
                      "inconsistent saved layout")
                if kind == "int":
                    cast, bits = reads.get(dest, (None, []))
                    check(stores.get(stored) == [["native", ["fromBits"]], [source]]
                          and cast == ["native", ["toBits"]] and len(bits) == 1,
                          "invalid saved integer")
                    dest, kind = bits[0], "float"
                else:
                    check(stored == source, "changed saved operand")
                check(types.get(stored) == types.get(dest) == kind and dest not in loans
                      and compact.get(dest) == ("uniform" if kind == "word" else None)
                      and reads.get(dest) == [["field", index, width], [owner]], "invalid return load")
                loads.add((pop, dest))
            cell, owner = fields[0], link
        check(offset == len(saved) and size <= 128, "insufficient or oversized return storage")
        pushes[push] = (point, cell)
        opened[pop] = (owner, rows)
        restores[pop] = (push, {dest: source for source, dest in saved})

    def projected(label, reg, root):
        for _ in range(4):
            op, operands = definitions[label].get(reg, ([], []))
            if (op[:1] != ["field"] or len(operands) != 1 or compact.get(reg) != "uniform"
                    or reg in loans or ["dup", reg] in blocks[label]["steps"]):
                return False
            if sum(code[:2] == op[:2] and xs == operands
                   for code, xs in definitions[label].values()) != 1:
                return False
            reg = operands[0]
            if reg == root:
                return True
        return False

    regions = {i: (blocks[i]["params"][:-2], blocks[i]["params"][-1], blocks[i]["params"][-2])
               for i in entries}
    regions.update({i: (blocks[up]["params"][:-2], link, None) for i, (link, _) in opened.items()})

    # A resumed search can test the result and tail-visit its saved sibling
    # on just one edge. Identify both edges before consuming the tail table.
    choices = {}
    for handler in handlers:
        end = blocks[handler]["exit"]
        if end[0] != "branch" or transfers.keys().isdisjoint(end[2:]):
            continue
        arms = end[2:]
        selected = [transfers[i] for i in arms if i in transfers]
        op, operands = definitions[handler].get(end[1], ([], []))
        tested = end[1] == result or (op[:1] == ["compare"] and result in operands)
        check(tested and len(arms) == 2 and len(selected) == 1
              and all(incoming.get(i) == [handler] for i in arms)
              and list(restores[handler][1]) == [selected[0][1]],
              "invalid conditional return")
        choices.update((i, handler) for i in arms)

    def sum_edge(label, end, fixed, root):
        prefix, value = end[2][:-2], end[2][-2]
        if root is not None:
            if end[1] == up:
                op, terms = definitions[label].get(value, (None, []))
                check(prefix == fixed[:-1] and op == ["arithmetic", "+"] and len(terms) == 2
                      and terms[0] == fixed[-1] != terms[1], "wrong leaf contribution")
            else:
                check(prefix == fixed, "changed incoming total")
            return
        check(label in transfers and end[1] == down and prefix[:-1] == fixed, "wrong sum continuation")
        known, total = set(fixed), result
        for reg, (op, operands) in definitions[label].items():
            if op[0] == "field" and operands == [frame]:
                continue
            if op[0] == "literal":
                known.add(reg)
                continue
            check(op == ["arithmetic", "+"] and len(operands) == 2 and total in operands
                  and operands[1 - operands.index(total)] in known, "nonlinear return sum")
            total = reg
        check(prefix[-1] == total, "lost partial sum")

    def callback_edge(label, end, fixed, called, root):
        f, before = fixed
        carry, actual, value, _ = end[2]
        terminal = end[1] == up
        if terminal:
            guard = callback_guard(blocks, definitions, incoming, label, carry, f, actual)
            check(guard is not None, "invalid return callback handoff")
            if called:
                check(called == "apply" and ["drop", f] not in blocks[label]["steps"],
                      "last callback must consume its owner")
        else:
            check(carry == f, "changed return callback")
            guard = label
        check(value not in (f, carry), "return callback escaped")
        consumed = 0
        prior = choices.get(guard, guard)
        if prior in handlers:
            used = guard in choices or bool(called) or not terminal
            check(points[handlers[prior] - 1]["needsCallback"] == used, "wrong pending callback demand")
            consumed = int(used)
        else:
            check(root is not None, "missing return callback guard")
        added = int(label in pushes and pushes[label][0]["needsCallback"])
        check(shift(definitions[guard], actual, before, added - consumed), "wrong return callback count")

    for label, block in blocks.items():
        end = block["exit"]
        defs = definitions[label]
        called = False
        region = regions.get(label)
        for step in block["steps"]:
            check(step[0] != "dup" or step[1] not in private, "duplicated return link")
        for reg, (op, operands) in defs.items():
            if callback:
                f = region[0][0] if region else None
                params = block.get("params", [])
                carry = params[0] if len(params) == 1 else None
                if op[0] in ("apply", "applyBorrowed"):
                    check(f is not None and operands[:1] == [f] and not {f, carry}.intersection(operands[1:])
                          and end[0] == "jump" and end[1] in (up, *entries), "wrong return callee")
                    called = op[0]
                else:
                    check(not {f, carry}.intersection(operands), "return callback escaped")
            if private.intersection(operands):
                check((label == up and op == ["tag", ["mixed"]] and operands == [frame])
                      or (label, reg) in loads
                      or ((label, reg) in writes and not private.intersection(operands[1:])),
                      "private return link escaped")
        if label == 0:
            check(end[:2] == ["jump", down] and len(end[2]) == len(descent) + 2
                  and defs.get(end[2][-1]) == [["immediate", 1], []], "invalid initial return link")
            if callback or summing:
                check([*end[2][:-3], end[2][-2]] == fn["parameters"]
                      and defs.get(end[2][-3]) == [["literal", 0], []],
                      "invalid initial callback count" if callback else "invalid initial sum")
            else:
                check(end[2][:-1] == fn["parameters"], "changed initial return arguments")
        elif end[0] == "jump" and end[1] in [up, *entries]:
            check(label in regions and regions[label] is not None, "missing return region")
            fixed, parent, root = regions[label]
            prefix = leading if end[1] == up else descent
            check(len(end[2]) == len(prefix) + 2 and (callback or summing or end[2][:-2] == fixed)
                  and not private.intersection(end[2][:-1]), "invalid return arguments")
            if callback:
                callback_edge(label, end, fixed, called, root)
            if summing:
                sum_edge(label, end, fixed, root)
            if end[1] == up:
                check(end[2][-1] == parent, "wrong enclosing return link")
                continue
            cursor, start = end[2][-2], label
            if label not in pushes:
                check(end[2][-1] == parent, "tail transfer changed the parent")
                check(transfers.pop(label, None) == (end[1], cursor), "wrong return tail destination")
                if label in choices:
                    start = choices[label]
                    check(["dup", cursor] not in block["steps"], "duplicated conditional child")
            else:
                point, link = pushes[label]
                check(link == parent, "wrong saved return link")
                if label in opened:
                    check(point["cells"] == opened[label][1], "changed return storage")
                else:
                    for source, width in point["cells"]:
                        check((root == source or projected(label, source, root))
                              and ["dup", source] not in block["steps"]
                              and any(op[0] == "field" and op[2] == width and xs == [source]
                                      and compact.get(i) == "uniform" for i, (op, xs) in defs.items()),
                              "unverified return storage")
            for _ in range(16):
                if start not in restores:
                    break
                check(["dup", cursor] not in blocks[start]["steps"], "duplicated pending child")
                start, aliases = restores[start]
                cursor = aliases.get(cursor)
            check(start in regions and regions[start] is not None
                  and projected(start, cursor, regions[start][2]), "invalid pending child")
        elif end[0] == "return":
            check(label == done and end[1] == result, "unexpected traversal result")
        elif end[0] != "trap":
            check(end[0] in ("branch", "jump") and not private.intersection(
                end[1:2] if end[0] == "branch" else end[2]), "invalid return transfer")
            for target in end[2:] if end[0] == "branch" else end[1:2]:
                check(target not in [0, up, *entries] and target in blocks
                      and (regions.setdefault(target, region) == region or blocks[target]["exit"] == ["trap"]
                           or (region is None and target in handlers)), "crossed return regions")
    check(not transfers, "unused return tail")


def traversal(fn, types, blocks):
    """Verify the private headers and the source of every parent and pending child."""
    layout = fn.get("traversal")
    if layout is None:
        return
    check(isinstance(layout, list) and len(layout) == 4 and layout[0] in ("map", "fold", "return"),
          "invalid traversal layout")
    kind, down, up, paths = layout
    check(type(down) is int and type(up) is int and down != up and 0 not in (down, up)
          and down in blocks and up in blocks, "invalid traversal headers")
    if kind == "fold":
        return fold_traversal(fn, types, blocks, down, up, paths)
    if kind == "return":
        return return_traversal(fn, types, blocks, down, up, paths)
    stages = traversal_paths(paths)
    n = len(fn["parameters"])
    slots = ["word"] * (n + 1)
    check(n in (1, 2) and len(blocks[down]["params"]) == len(blocks[up]["params"]),
          "invalid traversal state")
    for label in (down, up):
        header = blocks[label]
        check(not header["inherited"] and not set(header["params"]).intersection(fn["loans"])
              and [types[i] for i in header["params"]] in (slots, slots + ["int"]),
              "invalid traversal slots")
    cursor, context = blocks[down]["params"][n - 1:n + 1]
    mapped, pending = blocks[up]["params"][n - 1:n + 1]
    private = {context, pending}
    visits, returns, definitions = set(), {}, {}
    for label, block in blocks.items():
        end = block["exit"]
        check(end[0] not in ("link", "recur") and (end[0] != "return" or end[1] == mapped),
              "invalid traversal exit")
        defs = {s[1]: s[3:5] for s in block["steps"] if s[0] == "eval"}
        definitions[label] = defs
        copies = {s[1] for s in block["steps"] if s[0] == "dup"}
        check(not copies.intersection(private), "duplicated context")
        for op, args in defs.values():
            if op[0] not in ("tag", "field"):
                check(not private.intersection(args) or (op[0] == "make" and pending not in args),
                      "context escaped into a computation")
        if end[0] != "jump":
            continue
        if end[1] not in (down, up):
            check(not private.intersection(end[2]), "context escaped into a join")
            continue
        args = end[2]
        check(len(args) >= n + 1, "missing context argument")
        value, parent = args[n - 1:n + 1]

        def read(slot, source, index, width):
            expected = [["field", index, width], [source]]
            return (slot not in copies and defs.get(slot) == expected
                    and sum(item == expected for item in defs.values()) == 1)

        def cell(slot, tag, width):
            op, fields = defs.get(slot, ([], []))
            return (op == ["make", tag] and len(fields) == width
                    and all(types.get(i) == "word" for i in fields))

        def finish(path):
            tag, width, children, shell = path
            result, link = value, parent
            if shell is not None:
                outer, size, index = shell
                _, owner = defs.get(parent, ([], []))
                if (len(owner) != 1 or not cell(value, outer, size)
                        or not read(parent, owner[0], index, size)):
                    return False
                link = owner[0]
                result = defs[value][1][index]
                if any(not read(field, link, i, size)
                       for i, field in enumerate(defs[value][1]) if i != index):
                    return False
            return (cell(result, tag, width) and defs[result][1][children[-1]] == mapped
                    and read(link, pending, children[-1], width))

        if label == 0:
            check(end[1] == down and args[:n] == fn["parameters"]
                  and defs.get(parent) == [["immediate", 1], []],
                  "nonempty initial context")
        elif end[1] == up:
            if parent != context:
                returns[label] = {tag for tag, (path, pos) in stages.items()
                                  if pos == len(path[2]) - 1 and finish(path)}
                check(returns[label], "invalid context return")
        else:
            op, fields = defs.get(parent, ([], []))
            check(len(op) == 2 and op[0] == "make" and type(op[1]) is int and op[1] in stages,
                  "invalid context tag")
            state = op[1]
            check(state not in visits, "repeated traversal state")
            visits.add(state)
            (_, width, children, shell), index = stages[state]
            check(cell(parent, state, width), "incorrect context width")
            child = children[index]
            link = fields[child]
            if index == 0:
                source = cursor
                if shell is None:
                    check(link == context, "invalid parent link")
                else:
                    outer, size, pos = shell
                    _, owner = defs.get(value, ([], []))
                    check(len(owner) == 1 and read(owner[0], cursor, pos, size)
                          and cell(link, outer, size) and defs[link][1][pos] == context
                          and all(read(field, cursor, i, size)
                                  for i, field in enumerate(defs[link][1]) if i != pos),
                          "invalid outer link")
                    source = owner[0]
            else:
                previous = children[index - 1]
                check(fields[previous] == mapped and read(link, pending, previous, width),
                      "invalid continuation link")
                source = pending
            check(read(value, source, child, width)
                  and all(read(fields[i], source, i, width) for i in children[index + 1:]),
                  "invalid pending child")
    check(visits == stages.keys(), "missing traversal state")
    map_flow(blocks, definitions, down, up, n, stages, returns)


def array_drops(fn, types, blocks):
    """Content proofs are local to one word, independent of parameter classes."""
    evidence = fn.get("arrayDrops", [])
    if not evidence:
        return
    proofs = dict(evidence)
    check(len(evidence) == len(proofs) and all(
        type(slot) is int and types.get(slot) == "word" and proof in ("proven", "shadow")
        for slot, proof in evidence), "invalid integer array release evidence")
    for block in blocks.values():
        for step in block["steps"]:
            if step[0] == "eval" and step[1] in proofs:
                op = step[3]
                if op[0] == "call":
                    continue
                check(op[0] == "native", "invalid integer array producer")
                code = op[1]
                if code[0] in ("push", "pushReserved", "set"):
                    check(code[1] in ("int", "uniform", ["taggedInt", "proven"], ["taggedInt", "shadow"]),
                          "invalid integer array slot")
                else:
                    check(code[0] in ("repeat", "unique", "pushImmediate") or code[:2] == ["get", "uniform"],
                          "invalid integer array producer")


def project(fn, calls):
    types = dict(fn["registers"])
    blocks = {b["label"]: b for b in fn["blocks"]}
    check(len(blocks) == len(fn["blocks"]) and 0 in blocks, "invalid control-flow labels")
    check(not blocks[0]["inherited"] and blocks[0]["params"] == fn["captures"] + fn["parameters"],
          "entry parameters disagree with the captures and arguments")
    check(len(types) == len(fn["registers"]) and all(0 <= i < RESET for i in types),
          "invalid register identity")
    counts = fn.get("counts", [])
    check(len(counts) == len(dict(counts)) and all(slot in fn["parameters"] and types[slot] == "word"
                                                   for slot, _ in counts),
          "invalid release classification target")
    array_drops(fn, types, blocks)
    compact_fields(fn, types, blocks)
    traversal(fn, types, blocks)
    sig = fn["signature"]
    check(storage(blocks[0]) == ({} if sig["reuse"] is None else {INCOMING: sig["reuse"]}),
          "entry storage differs from the reuse convention")
    check([types[i] for i in fn["parameters"]] == sig["arguments"], "entry argument layout mismatch")
    loans = set(fn["captures"])
    loans.update(x for x, borrowed in zip(fn["parameters"], sig["borrowed"], strict=True) if borrowed)
    cursors = cursor_aliases(fn, types, blocks, loans)
    loans.update(cursors)
    loans.update(slot_aliases(fn, types, blocks, loans, calls))
    check(loans == set(fn["loans"]), "loan set disagrees with the call convention")
    moves(fn, types, blocks, loans)
    payload_guards(blocks)
    tracked = {i for i, rep in types.items() if owner_width(rep)}
    owners = tracked - loans
    result = []
    for label, block in blocks.items():
        incoming = [i for i in block["params"] + block["inherited"] if i in tracked]
        retained = [i for i in incoming if i in loans]
        retained.extend(s[1] for s in block["steps"] if s[0] == "eval" and s[1] in loans)
        tokens = storage(block)
        incoming = [*tokens, *incoming]
        actions = list(steps(block, types, tracked, calls, tokens, blocks))
        exit = block["exit"]
        targets = [(None, [])]
        consumed = []
        if exit[0] == "branch":
            targets = [(exit[2], block["yes"]), (exit[3], block["no"])]
        elif exit[0] == "jump":
            targets = [(exit[1], [])]
            consumed = [arg for arg in exit[2] if arg not in cursors]
            check([types[i] for i in exit[2]] == [types[i] for i in blocks[exit[1]]["params"]],
                  "jump crosses incompatible layouts")
        elif exit[0] in {"link", "recur"}:
            check([types[i] for i in exit[-1]] == sig["arguments"], "invalid loop arguments")
            if exit[0] == "link":
                check(sig["result"] == "word", "link requires an owned result")
                consumed = destinations(block, types)
            for i, loan in enumerate(sig["borrowed"]):
                arg = exit[-1][i]
                if loan:
                    param = fn["parameters"][i]
                    descends = exit[0] == "recur" and dict(fn.get("peeks", [])).get(arg) == param
                    check(arg == param or {arg, param} <= cursors or descends, "loop changes a loan")
                else:
                    consumed.append(arg)
        elif exit[0] == "return":
            check(types[exit[1]] == sig["result"], "wrong return layout")
            if "borrowedFrom" not in sig:
                consumed = exit[1:]
        else:
            check(exit == ["trap"], "unknown control-flow exit")
        outgoing = [i for i in reversed(consumed) if i in tracked] + retained
        paths = []
        check(len(block["free"]) == 2 and all(isinstance(keys, list) for keys in block["free"])
              and (len(targets) == 2 or not block["free"][1]),
              "invalid token cleanup paths")
        for index, (target, drops) in enumerate(targets):
            remaining = tokens.copy()
            release = [token_id(k) for k in block["free"][index]]
            for key in release:
                check(key in remaining, "free of an unavailable token")
                remaining.pop(key)
            expected = {} if target is None else storage(blocks[target])
            check(remaining == expected, "unbalanced token transfer or mismatched width")
            inherited = [] if target is None else blocks[target]["inherited"]
            # The successor's storage slots determine the order of the
            # block arguments, independently of the order of the resets.
            transfers = [*expected, *[i for i in inherited if i in owners], *outgoing]
            paths.append({"drops": [*release, *drops], "transfers": transfers})
        result.append({"id": label, "params": incoming, "paths": paths, "steps": actions})
    return {"id": fn["id"], "borrowed": sig["borrowed"], "blocks": result}
