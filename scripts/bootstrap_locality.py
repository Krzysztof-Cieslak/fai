"""Replay Rust ownership graphs through the Fai locality analyses without emitting the graphs."""

import json
import re

from bootstrap_native import check
from bootstrap_observations import same


KINDS = {"localAcquisitions", "localBudget", "localFirst", "programAcquisitions",
         "programFirst", "programResult", "programPublishes", "programBudget"}
REASONS = {
    "local": "ProvenRoot", "immediate": "Immediate", "permanent": "Immortal", "input": "Input",
    "global": "Global", "call": "Call", "foreign": "Foreign", "published": "Published",
    "primitive": "Primitive", "projection": "Projection", "representation": "Representation",
    "merge": "Merge", "loop": "Loop", "destination": "Destination", "reset": "ResetLifetime",
    "depth": "SummaryDepth", "limit": "Limit",
}


def identify(case):
    whole = case["kind"].startswith("program")
    module = "program/" if whole else ""
    prefix = "locality::program::tests::" if whole else "locality::tests::"
    check(case["kind"] in KINDS and case.get("query") and case["library"] == "ownership"
          and case["origin"] == f"crates/fai-rc/src/locality/{module}tests.rs"
          and case["test"].startswith(prefix) and case["focus"] == "definitions.json"
          and len(case["files"]) == 1 and case["files"][0][0] == case["focus"],
          "wrong locality fixture origin")
    return case["files"][0][1]


def symbol(identity):
    name = identity["name"]
    check(identity["module"] == "M" and re.fullmatch("[A-Za-z][A-Za-z0-9_]*", name),
          "invalid fixture symbol")
    return name


def ids(values):
    return ",".join(map(str, values)) or "-"


def words(*items):
    return " ".join(map(str, items))


class Blocks:
    """Lower the fixture's expression tree in evaluation order to Fai's argument and block slots.

    Let aliases name the same slot. A conditional carries the selected result
    through a block parameter. Construction inputs, captures and RC actions
    remain in source order. Unknown operations are never approximated.
    """

    def __init__(self, fn):
        self.captures = fn["captures"]
        self.params = fn["params"]
        args = self.captures + self.params
        self.next = max(args, default=-1) + 1
        self.width = {}
        self.scalars = []
        self.tokens = {}
        self.blocks = []
        self.start(args, [])
        body = fn["body"]
        if isinstance(body["kind"], dict) and "Join" in body["kind"]:
            loop = body["kind"]["Join"]
            same("entry loop parameters", self.params, loop["params"])
            body = loop["body"]
        result = self.value(body, {i: i for i in args})
        if result is not None:
            self.close("return", result)
        check(self.blocks[-1]["exit"] and not self.tokens, "incomplete locality graph")

    def start(self, params, inherited):
        self.blocks.append({"header": words(len(self.blocks), ids(params), ids(sorted(set(inherited)))),
                            "steps": [], "exit": None})
        self.literals = {}
        return len(self.blocks) - 1

    def close(self, *args):
        block = self.blocks[-1]
        check(block["exit"] is None, "two exits from a locality block")
        block["exit"] = words(*args)

    def fresh(self):
        slot = self.next
        self.next += 1
        return slot

    def step(self, *parts):
        check(not self.blocks[-1]["exit"], "operation after a locality exit")
        self.blocks[-1]["steps"].append(words(*parts))

    def emit(self, name, *args):
        slot = self.fresh()
        self.step(name, slot, *args)
        return slot

    def arguments(self, nodes, env):
        values = [self.value(node, env) for node in nodes]
        check(None not in values, "terminal locality expression used as an argument")
        return values

    def branch(self, expr, env):
        condition = self.value(expr["cond"], env)
        parent = self.blocks[-1]
        edges, predecessors = [], []
        for side in ("then", "els"):
            edges.append(self.start([], env.values()))
            value = self.value(expr[side], env)
            if value is not None:
                predecessors.append((self.blocks[-1], value))
        parent["exit"] = words("branch", condition, *edges)
        if not predecessors:
            return None
        result = self.fresh()
        join = self.start([result], env.values())
        for block, value in predecessors:
            block["exit"] = words("jump", join, value)
        return result

    def value(self, expr, env):
        node = expr["kind"]
        if node == "Error":
            self.close("trap")
            return None
        [(op, data)] = node.items()
        if op == "Lit":
            check(data == "Unit" or data in ({"Bool": True}, {"Bool": False}), "unsupported literal")
            bits = 3 if data == {"Bool": True} else 1
            if bits not in self.literals:
                self.literals[bits] = self.emit("immediate", bits)
            return self.literals[bits]
        if op == "Local":
            return env[data]
        if op == "Global":
            check(expr["ty"] != "Arrow", "unexpected function-valued initializer")
            return self.emit("call", symbol(data), "-")
        if op in ("Dup", "Drop"):
            self.step(op.lower(), env[data["local"]])
            return self.value(data["body"], env)
        if op in ("Let", "LetMany"):
            value = self.value(data["value"], env)
            if value is None:
                return None
            following = dict(env)
            if op == "Let":
                following[data["local"]] = value
            else:
                for index, local in enumerate(data["locals"]):
                    following[local] = self.emit("part", value, index)
            return self.value(data["body"], following)
        if op == "Spread":
            return self.emit("pack", ids(self.arguments(data["components"], env)))
        if op == "If":
            return self.branch(data, env)
        if op == "Recur":
            self.close("recur", ids(self.arguments(data["args"], env)))
            return None
        if op == "MakeData":
            args = self.arguments(data["args"], env)
            check(data["scalars"] == 0, "unexpected stored scalar in locality input")
            if data["niche"] is not None:
                check(data["niche"] == "B" and data["tag"] == 1 and len(args) == 1 and data["reuse"] is None,
                      "unexpected niche transport")
                return self.emit("tagged", data["tag"], args[0])
            token = "-" if data["reuse"] is None else self.tokens.pop(data["reuse"])
            result = self.emit("make", data["tag"], ids(args), token)
            self.width[result] = len(args)
            return result
        if op == "MakeClosure":
            check(data["alloc"] == "Heap" and data["captures"], "unexpected closure placement")
            return self.emit("closure", data["func"], ids(env[n] for n in data["captures"]))
        if op == "Reset":
            owner = self.value(data["value"], env)
            check(data["token"] not in self.tokens, "duplicate reuse token")
            self.tokens[data["token"]] = owner
            self.step("reset", owner)
            return self.value(data["body"], env)
        if op == "FreeReuse":
            self.tokens.pop(data["token"])
            return self.value(data["body"], env)
        if op in ("DataTag", "DataField"):
            check(data["niche"] is None, "unexpected niche projection")
            owner = self.value(data["base"], env)
            if op == "DataTag":
                return self.emit("tag", owner)
            ty = data["base"]["ty"]
            width = len(ty["Tuple"]) if isinstance(ty, dict) and "Tuple" in ty else self.width[owner]
            index = data["index"]["Const"]
            check(0 <= index < width, "invalid fixture projection")
            slot = self.emit("field", owner, index, width)
            if data["scalar"]:
                same("physical scalar projection", "Float", expr["ty"])
                self.scalars.append(slot)
            return slot
        if op == "App":
            check(data["alloc"] == "Heap" and not data["reuse"], "unsupported application ABI")
            fn = data["func"]
            direct = fn["kind"].get("Global")
            if direct:
                return self.emit("call", symbol(direct), ids(self.arguments(data["args"], env)))
            callee = self.value(fn, env)
            return self.emit("apply", callee, ids(self.arguments(data["args"], env)))
        if op == "Foreign":
            check(data["symbol"] == "fai_send" and not data["marshalled"], "unknown publication boundary")
            [arg] = self.arguments(data["args"], env)
            return self.emit("publish", arg)
        if op == "Prim":
            name = {"Hash": "hash", "ArrayPush": "push"}.get(data["op"])
            check(name is not None, "unrecognized primitive")
            return self.emit(name, *self.arguments(data["args"], env))
        raise ValueError(f"unsupported diagnostic instruction: {op}")

    def frame(self, index):
        header = words(index, ids(self.captures), ids(self.params), ids(self.scalars))
        blocks = ["|".join([b["header"], b["exit"], *b["steps"]]) for b in self.blocks]
        return ";".join([header, *blocks])


def frames(case):
    definitions = json.loads(identify(case))
    result = {}
    for definition in definitions:
        name = symbol(definition["id"])
        check(name not in result and definition["fns"] and not definition["reuse_entry"] and not definition["reuse_sig"],
              "ambiguous ownership definition")
        fns = [Blocks(fn).frame(i or -1) for i, fn in enumerate(definition["fns"])]
        result[name] = "#".join([name, *fns])
    check(case["name"] in result, "missing locality subject")
    return "\t".join(result.values())


def step_text(step):
    """Read back real Fai instructions independently of the input tree traversal."""
    if step[0] in {"dup", "drop", "reset"}:
        return words(*step)
    tag, slot, origin, code, args, token = step
    check(tag == "eval" and slot == origin and (token is None or code[0] == "make"), "bad graph operation")
    op = code[0]
    if op == "make":
        return words(op, slot, code[1], ids(args), "-" if token is None else token)
    if op == "immediate":
        check(not args, "literal with arguments")
        return words(op, slot, code[1])
    if op == "tagged":
        return words(op, slot, code[1], *args)
    if op == "tag" and code[1] == ["general"]:
        return words(op, slot, *args)
    if op in {"field", "part"}:
        return words(op, slot, *args, *code[1:])
    if op == "pack":
        return words(op, slot, ids(args))
    if op == "call" and code[1][0] == "M":
        return words(op, slot, code[1][1], ids(args))
    if op == "apply":
        return words(op, slot, args[0], ids(args[1:]))
    if op == "closure":
        return words(op, slot, code[1], ids(args))
    if code == ["foreign", "fai_send", [["apply", "Unit", []]], ["apply", "Unit", []]]:
        return words("publish", slot, *args)
    if code == ["native", ["hash", "guard"]] or code == ["native", ["push", "dynamic"]]:
        return words(code[1][0], slot, *args)
    raise ValueError(f"unexpected locality operation {code}")


def function_text(fn):
    raw = [i for i, rep in fn["registers"] if rep == "float"]
    lines = [words(fn["id"], ids(fn["captures"]), ids(fn["parameters"]), ids(raw))]
    closures = []
    for block in fn["blocks"]:
        check(not block["yes"] and not block["no"] and not block["storage"] and not any(block["free"]),
              "unexpected conditional cleanup")
        row = words(block["label"], ids(block["params"]), ids(block["inherited"]))
        exit_ = words(*(ids(v) if isinstance(v, list) else v for v in block["exit"]))
        for step in block["steps"]:
            if step[0] == "eval" and step[3][0] == "closure":
                closures.append([step[1], "heap"])
        lines.append("|".join([row, exit_, *map(step_text, block["steps"])]))
    same("capturing closure placement", sorted(closures), fn["closures"])
    return ";".join(lines)


def graph(defs):
    lines, functions = [], []
    for definition in defs:
        module, name = definition["id"]
        check(module == "M" and definition["entry"]["id"] == -1, "wrong locality entry")
        bodies = [definition["entry"]]
        for key, fn in definition["lambdas"]:
            same("lifted body index", key, fn["id"])
            bodies.append(fn)
        lines.append("#".join([name, *map(function_text, bodies)]))
        functions.extend((f"{module}.{name}", fn) for fn in bodies)
    return "\t".join(lines), functions


def sites(fn):
    result = []
    for block in fn["blocks"]:
        for i, step in enumerate(block["steps"]):
            kind = {"dup": "acquire", "drop": "release", "reset": "reset"}.get(step[0])
            if step[0] == "eval":
                if step[3][0] == "make":
                    kind = "allocate" if step[-1] is None else "reconstruct"
                elif step[3][0] == "closure":
                    kind = "closure"
            if kind:
                result.append([block["label"], i, step[1], kind])
    return result


def provenance(value):
    if isinstance(value, list) or len(value["roots"]) > 1:
        return ["mixed", 0, []]
    if value["reason"] is not None or not value["roots"]:
        return ["unknown", 0, []]
    [root] = value["roots"]
    if root[0] == "fresh":
        return ["fresh", 0, []]
    check(root[0] == "parameter", "unknown result origin")
    return ["field" if root[2] else "input", root[1], root[2]]


def project(case, row):
    frame, functions = graph(row["definitions"])
    same("round-trip of ownership fixture", frames(case), frame)
    check(row["converged"] is True and 1 <= row["rounds"] <= 12, "incomplete locality propagation")
    kind = case["kind"]
    answers = {}
    for (name, fn), local, program in zip(functions, row["local"], row["program"], strict=True):
        for item in (local, program):
            same("analyzed function", [name, fn["id"]], item["key"])
            same("analyzed inputs", [len(fn["parameters"]), len(fn["captures"])],
                 [item["arity"], item["captures"]])
            same("classification sites", sites(fn), [entry[:4] for entry in item["sites"]])
            check(type(item["limited"]) is bool and item["work"] > 0 and
                  all(s[4] in REASONS and (not item["limited"] or s[4] == "limit") for s in item["sites"]),
                  "invalid locality outcomes")
        if fn["id"] == -1:
            answers[name] = local if kind.startswith("local") else program
    subject = answers["M." + case["name"]]
    actions = subject["sites"]
    if kind.endswith("Acquisitions"):
        return [REASONS[s[4]] for s in actions if s[3] == "acquire"]
    if kind.endswith("First"):
        return REASONS[actions[0][4]]
    if kind == "programResult":
        return provenance(subject["result"])
    if kind == "programPublishes":
        return [i in subject["publishes"] for i in range(subject["arity"] + subject["captures"])]
    if kind == "programBudget":
        return [row["converged"], subject["limited"]]
    check(kind == "localBudget", "unexpected locality observation")
    return [subject["limited"], len(actions)]
