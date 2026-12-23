"""Verify mutual transfers against each member's separately emitted ownership and machine code."""

from collections import defaultdict
import re

from bootstrap_native import check
import bootstrap_observations as observations
from bootstrap_observations import Difference, same
import bootstrap_rebuild as rebuild


KINDS = {"mutualGroups", "combinedLoop", "loopTransfers"}
LAMBDA = "cases::no_mutual_with_nested_lambda"


def identify(case):
    check(case["origin"] in {"crates/fai-rc/src/tests.rs", "crates/fai-rc/src/cases.rs"}
          and case["library"] == "sdk" and case["kind"] in KINDS
          and bool(case.get("query")) == (case["kind"] != "loopTransfers")
          and len(case["files"]) == 1 and case["files"][0][0] == case["focus"] == "M.fai",
          "unexpected mutual recursion fixture")
    # Each original input has only simple top-level function and value names.
    return sorted("M." + name for name in re.findall(r"(?m)^let (\w+) ", case["files"][0][1]))


def inspect(session, paths, request, names, mode):
    result = {}
    for name in names:
        row = request(session.process(mode), "inspect", [name, *paths])
        check(row["ok"] and not row["diagnostics"] and not row["generated"], "missing recursive member")
        same("complete recursive source", names, sorted(row["bindings"]))
        proof = observations.verify_native(name, row, session.tools, session.oracle, session.folder)
        result[name] = {**proof, "code": row["batch"], "typedSource": row["typed"], "definition": row["definition"]}
    return result


def entry(row):
    return row["code"]["functions"][0]


def checked(name, row):
    same("recursive member name", name, ".".join(row["definition"]["id"]))
    same("recursive ownership", row["owned"], rebuild.digest(row["definition"]))
    same("recursive instructions", row["batch"], rebuild.digest(row["code"]))
    same("recursive typed input", row["typed"], rebuild.digest(row["typedSource"]))
    check(row["blocks"] > 0 and all(re.fullmatch("[0-9a-f]{64}", row[key]) for key in ("object", "worker")),
          "missing recursive worker or object")
    observations.verify_signature(name, row["definition"]["entry"]["signature"], row["code"])


def outputs(op, imports):
    if op == "cold" or any(tag in op for tag in ("store", "storeInBounds", "stackStore")):
        return 0
    if "call" in op:
        return len(imports[op["call"][0]]["returns"])
    if "indirect" in op:
        return len(op["indirect"][2])
    if "addOverflow" in op or "subOverflow" in op:
        return 2
    return 1


def shifted(exit_, base):
    def edge(target):
        label, args = target
        return [base + label, args]
    if "jump" in exit_:
        return {"jump": edge(exit_["jump"])}
    if "branch" in exit_:
        flag, yes, no = exit_["branch"]
        return {"branch": [flag, edge(yes), edge(no)]}
    return exit_


def merged(before, members):
    """Each edge carries the target's own arity. No common slot may acquire a member-specific type."""
    heads, bases, transfers = {}, {}, defaultdict(set)
    result = []
    start = 1
    for name in members:
        fn = entry(before[name])
        heads[fn["signature"]["name"]] = name
        bases[name] = start
        start += len(fn["blocks"])
    check(len(heads) == len(members) and len(members) >= 2, "not a group of distinct members")
    for name in members:
        code = before[name]["code"]
        imports = {s["name"]: s for s in code["imports"]}
        for block in entry(before[name])["blocks"]:
            ops, exit_ = block["ops"], block["exit"]
            tail = ops[-1].get("call") if ops and isinstance(ops[-1], dict) and "return" in exit_ else None
            if not tail or tail[0] not in heads:
                result.append({**block, "exit": shifted(exit_, bases[name])})
                continue
            symbol, args = tail
            target = heads[symbol]
            signature = entry(before[target])["signature"]
            same("imported sibling declaration", signature, imports[symbol])
            same("member arguments", len(signature["params"]), len(args))
            first = len(block["params"]) + sum(outputs(op, imports) for op in ops[:-1])
            same("unmodified tail result", list(range(first, first + len(signature["returns"]))), exit_["return"])
            transfers[name].add(target)
            result.append({**block, "ops": ops[:-1], "exit": {"jump": [bases[target], args]}})
    for name in members:
        reached, pending = set(), [name]
        while pending:
            target = pending.pop()
            if target not in reached:
                reached.add(target)
                pending.extend(transfers[target])
        same("strongly connected transfers", sorted(members), sorted(reached))
    return bases, result


def data(rows):
    items = {}
    for row in rows:
        for item in row["code"]["data"]:
            key = item["name"]
            if key.startswith(("text_", "lit_ff_")):
                check(not item["export"] and not item["writable"], "a shared literal must stay private and immutable")
                same("shared literal bytes", items.setdefault(key, item), item)
    return items


def compare(before, after):
    same("unchanged member names", sorted(before), sorted(after))
    groups = defaultdict(list)
    for name, row in after.items():
        original = before[name]
        same("unchanged typed member", original["typed"], row["typed"])
        if row["batch"] == original["batch"]:
            continue
        if len(after) == 1:
            check(any(b["exit"][0] == "recur" for b in row["definition"]["entry"]["blocks"]),
                  "a single member needs a self back edge")
            continue
        same("pre-transfer ownership", original["owned"], row["owned"])
        same("first-class wrappers", original["code"]["functions"][1:], row["code"]["functions"][1:])
        check(len(row["code"]["functions"]) >= 2, "missing first-class wrapper")
        groups[rebuild.digest(entry(row)["blocks"][1:])].append(name)
    result = []
    for names in groups.values():
        names.sort()
        bases, blocks = merged(before, names)
        literals = data(before[name] for name in names)
        for name in names:
            fn = entry(before[name])
            same("literal graph available from each entry", literals, data([after[name]]))
            params = fn["signature"]["params"]
            dispatch = {"params": params, "ops": [], "exit": {"jump": [bases[name], list(range(len(params)))]}}
            same("complete combined entry", {**fn, "blocks": [dispatch, *blocks], "slots": []}, entry(after[name]))
        result.append([name.removeprefix("M.") for name in names])
    return sorted(result)


def project(case, facts):
    names = identify(case)
    actual = facts["members"]
    same("mutual selection", names, sorted(actual))
    for name, row in actual.items():
        checked(name, row)
    if facts.get("mode") == "no-inline":
        check(case["test"] == LAMBDA, "unexpected mutual control")
        for name, other in (("M.f", "M.g"), ("M.g", "M.f")):
            expected = entry(actual[other])["signature"]["name"]
            check(any(o.get("call", [None])[0] == expected for b in entry(actual[name])["blocks"]
                      for o in b["ops"] if isinstance(o, dict)), "missing sibling call")
        return []
    same("ordinary mutual optimization", "default", facts["mode"])
    for name, row in facts["separate"].items():
        checked(name, row)
    groups = compare(facts["separate"], actual)
    if case["kind"] == "combinedLoop":
        # The block verifier checks each ownership graph before combining
        # it. Only the final tail calls change in the combined machine code.
        [members] = [group for group in groups if case["name"] in group]
        group = ["M." + member for member in members]
        separate = facts["separate"]
        sound = all(actual[key]["owned"] == separate[key]["owned"] and actual[key]["blocks"] > 0 for key in group)
        flattened = all(len(entry(actual[key])["blocks"]) == 1 + sum(len(entry(separate[k])["blocks"]) for k in group)
                        for key in group)
        bridges = all(len(actual[key]["code"]["functions"]) > 1 and
                      actual[key]["code"]["functions"][1:] == separate[key]["code"]["functions"][1:] for key in group)
        return [sound, flattened, bridges]
    if case["kind"] == "loopTransfers":
        [members] = groups
        return members
    return groups


def observe(session, case, paths, request):
    session.last = None
    names = identify(case)
    facts = {"members": inspect(session, paths, request, names, "default"), "mode": session.control or "default"}
    if not session.control:
        facts["separate"] = inspect(session, paths, request, names, "no-loops")
    facts["answer"] = project(case, facts)
    try:
        same("recursive groups", case["expected"], facts["answer"])
        return {case["kind"]: 1, "checkedMembers": len(names)}, facts
    except Difference as delta:
        return {}, {**facts, "difference": vars(delta)}


def verify(case, item):
    facts = item["evidence"]
    same("saved mutual answer", project(case, facts), facts["answer"])
    if "difference" in item:
        check(case["test"] == LAMBDA and case["expected"] == [] and facts["answer"] == [["f", "g"]],
              "unreviewed mutual difference")
        same("loop rejection reason", {"observation": "recursive groups", "expected": [], "actual": [["f", "g"]]},
             item["difference"])
    else:
        same("mutual observation", case["expected"], facts["answer"])
        same("checked recursive members", {case["kind"]: 1, "checkedMembers": len(facts["members"])},
             item["assertions"])


def control(inputs, ordinary, disabled):
    [case] = inputs
    check(case["test"] == LAMBDA and not ordinary["queryAssertions"] and disabled["queryAssertions"],
          "unexpected lambda replay")
    [before] = ordinary["observations"]
    [after] = disabled["observations"]
    verify(case, before)
    verify(case, after)
    same("lambda control modes", ["default", "no-inline"], [o["evidence"]["mode"] for o in (before, after)])
    def function(item):
        return item["evidence"]["members"]["M.f"]
    fast, slow = function(before), function(after)
    same("source of reduced lambda", fast["typed"], slow["typed"])
    nodes = dict(fast["typedSource"]["nodes"])
    [site] = [i for i, node in nodes.items() if node[0] == "lambda"]
    _, [[_, [tag, slot]]], body = nodes[site]
    check(tag == "bind" and nodes[body] == ["local", slot], "expected an identity lambda")
    [arg] = [node[2][0] for node in nodes.values() if node[0] == "application"
             and nodes[node[1]] == ["alias", site] and len(node[2]) == 1]
    same("saturated lambda input", ["constant", ["integer", 0]], nodes[arg])
    [result] = [s for b in fast["definition"]["entry"]["blocks"] for s in b["steps"]
                if s[0] == "eval" and s[2] == arg and b["exit"] == ["return", s[1]]]
    same("returned lambda argument", [["literal", 0], [], None], result[3:])
    def operations(row):
        return [s[3] for b in row["definition"]["entry"]["blocks"] for s in b["steps"] if s[0] == "eval"]
    check(not fast["definition"]["lambdas"] and ["apply"] not in operations(fast)
          and ["closure", site] not in operations(fast) and ["literal", 0] in operations(fast)
          and ["closure", site] in operations(slow) and ["apply"] in operations(slow)
          and len(slow["definition"]["lambdas"]) == 1, "missing original or reduced lambda")
