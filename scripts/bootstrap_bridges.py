"""Interpret the emitted first-class wrappers for the source ABI tests.

Use distinct symbols for the input words and for each returned lane. Run both
Result tags through the actual control flow, including the tag a constant
producer never returns. The Rust query supplies the expected logical value.
"""

import hashlib
import re
import struct

from bootstrap_native import check
from bootstrap_observations import query_answer, same, verify_signature
from bootstrap_rebuild import digest


def paired(case, query, observation):
    """Recheck the original batch after relocation and bind it to the replayed query."""
    proof = observation["evidence"]
    for key in ("typed", "owned", "batch", "worker", "object", "blocks"):
        same("ABI query and wrapper " + key, query["evidence"][key], proof[key])
    same("returned ABI", case["expected"], query["evidence"]["answer"])
    same("first-class wrapper paths", verify(case, proof), observation["assertions"])


def results(rep):
    """Supply native return lanes and the expected value seen by an indirect caller."""
    def lane(index):
        return "lane", index

    if rep == "Uniform":
        yield [lane(0)], lane(0)
    elif rep == {"Spread": ["Uniform", "Uniform"]}:
        yield [lane(0), lane(1)], ("cell", 0, lane(0), lane(1))
    else:
        check(isinstance(rep, dict) and set(rep) == {"TaggedResult"}, "unsupported wrapper result")
        widths = rep["TaggedResult"]
        check(len(widths) == 2 and all(type(n) is int and n in (0, 2, 3, 4) for n in widths),
              "unsupported wrapper payload")
        for tag, size in enumerate(widths):
            words = [lane(i) for i in range(max(1, max(widths)))]
            payload = ("cell", 0, *words[:size]) if size else words[0]
            yield [*words, tag], ("cell", tag, payload)


def compact(header, fields):
    """Decode a local, single-owner cell with a uniform payload."""
    check(type(header) is int, "noninteger compact header")
    tag = (header >> 40) & 0x7ff
    same("compact header", (1 << 63) | (len(fields) << 59) | (tag << 40) | 1, header % (1 << 64))
    return "cell", tag, *fields


def interpret(blocks, target, shape, imports, returns):
    """Follow one wrapper path. Only loads from the incoming argument vector are valid."""
    args = [("input", i) for i in range(len(shape["arguments"]))]
    direct = [0] if shape["reuse"] is not None else []
    conversions = []
    for word, rep, loan in zip(args, shape["arguments"], shape["borrowed"], strict=True):
        if rep == "word":
            direct.append(word)
        else:
            check(rep in ("int", "float"), "unsupported wrapper argument")
            conversions.append((rep, word))
            if not (rep == "int" and loan):
                direct.append((rep, word))

    visited, loaded, converted, dropped = set(), [], [], []
    params = ["environment", "slots"]
    called = False
    index = 0
    while True:
        check(type(index) is int and 0 <= index < len(blocks) and index not in visited,
              "invalid or cyclic wrapper edge")
        visited.add(index)
        block = blocks[index]
        same("wrapper block parameters", ["i64"] * len(params), block["params"])
        values = list(params)

        def get(reg):
            check(type(reg) is int and 0 <= reg < len(values), "invalid wrapper register")
            return values[reg]

        for instruction in block["ops"]:
            [(op, data)] = instruction.items()
            if op == "load":
                ty, base, offset = data
                check(not called and ty == "i64" and get(base) == "slots" and type(offset) is int
                      and 0 <= offset < 8 * len(args) and offset % 8 == 0, "invalid argument load")
                loaded.append(args[offset // 8])
                values.append(loaded[-1])
            elif op == "const":
                ty, number = data
                check(ty == "i64" and type(number) is int, "invalid wrapper constant")
                values.append(number)
            elif op == "bin":
                kind, a, b = data
                check(kind == "eq" and type(get(a)) is type(get(b)) is int, "invalid result test")
                values.append(get(a) == get(b))
            elif op == "imm":
                kind, reg, n = data
                value = get(reg)
                check(type(value) is type(n) is int and (kind == "or" or (kind == "shl" and 0 <= n < 64)),
                      "invalid header operation")
                values.append(value | n if kind == "or" else value << n)
            elif op == "call":
                symbol, registers = data
                inputs = list(map(get, registers))
                if symbol == target:
                    check(not called, "repeated direct call")
                    same("wrapper argument loads", args, loaded)
                    same("wrapper scalar conversions", conversions, converted)
                    same("consumed scalar arguments", [word for _, word in conversions], dropped)
                    same("direct call arguments", direct, inputs)
                    values.extend(returns)
                    called = True
                    continue
                output = ["i64"]
                if symbol in ("fai_marshal_int", "fai_marshal_float"):
                    [word] = inputs
                    check(not called and word not in dropped, "conversion after release")
                    rep = symbol.removeprefix("fai_marshal_")
                    converted.append((rep, word))
                    values.append(converted[-1])
                    if rep == "float":
                        output = ["f64"]
                elif symbol == "fai_drop":
                    [word] = inputs
                    check(not called and word in [v for _, v in converted], "invalid argument release")
                    dropped.append(word)
                    output = []
                else:
                    check(called and 2 <= len(inputs) <= 5 and symbol == f"fai_make_compact{len(inputs) - 1}",
                          f"unexpected wrapper call {symbol}")
                    values.append(compact(inputs[0], inputs[1:]))
                same("runtime bridge import", {"name": symbol, "params": ["i64"] * len(inputs),
                                              "returns": output}, imports.get(symbol))
            else:
                raise ValueError(f"unexpected wrapper operation {op}")
        [(exit_kind, exit_args)] = block["exit"].items()
        if exit_kind == "return":
            check(called, "wrapper returned before the direct call")
            [reg] = exit_args
            return get(reg), visited
        if exit_kind == "branch":
            reg, yes, no = exit_args
            check(type(get(reg)) is bool, "invalid wrapper branch predicate")
            index, arguments = yes if get(reg) else no
        else:
            check(exit_kind == "jump", "unexpected wrapper exit")
            index, arguments = exit_args
        params = list(map(get, arguments))


def verify(case, proof):
    row = proof["bridge"]
    batch, definition = row["batch"], row["definition"]
    for key, item in (("owned", definition), ("batch", batch), ("typed", row["typed"])):
        same("retained bridge " + key, proof[key], digest(item))
    module, name = definition["id"]
    declaration = re.search(r"(?m)^\s*module\s+([A-Za-z_][\w']*)", dict(case["files"])[case["focus"]])
    check(declaration and declaration[1] == module, "first-class wrapper belongs to another module")
    same("bridge subject", case["name"], name)
    same("bridge typed subject", definition["id"], row["typed"]["id"])
    arity = row["typed"]["source"]["signature"][0]
    abi = case["expected"]
    check(abi["register_abi"] is True and arity == len(abi["params"]) > 0, "expected a direct source entry")
    same("complete source ABI", abi, query_answer({**case, "kind": "abi"}, row))
    subject = module + "." + name
    shape = definition["entry"]["signature"]
    verify_signature(subject, shape, batch)
    prefix = "ff_" + hashlib.sha256(subject.encode()).hexdigest() + "_"
    [direct] = [f["signature"] for f in batch["functions"]
                if f["export"] and f["signature"]["name"].startswith(prefix)]
    [wrapper] = [f for f in batch["functions"] if f["signature"]["name"] == prefix + "value"]
    check(not wrapper["export"] and not wrapper["slots"], "expected a private register-only wrapper")
    [closure] = [item for item in batch["data"] if item["name"] == prefix + "closure"]
    same("static closure", {
        "name": prefix + "closure", "export": True, "writable": False, "align": 8,
        "bytes": list(struct.pack("<6Q", 1 << 38, 0, 48, 0, arity, 0)),
        "relocations": [[8, "FAI_CLOSURE_DESC"], [24, prefix + "value"]],
    }, closure)
    imports = {entry["name"]: entry for entry in batch["imports"]}
    check(len(imports) == len(batch["imports"]), "duplicate wrapper import")
    blocks, visited, paths = wrapper["blocks"], set(), 0
    for words, expected in results(abi["ret"]):
        same("native return width", len(words), len(direct["returns"]))
        actual, reached = interpret(blocks, direct["name"], shape, imports, words)
        same("reconstructed value", expected, actual)
        visited.update(reached)
        paths += 1
    check(visited == set(range(len(blocks))), "unverified wrapper block")
    return {"valueBridge": 1, "bridgePaths": paths, "bridgeBlocks": len(visited)}
