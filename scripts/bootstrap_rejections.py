"""Observe the back end on three fixed, rejected programs without weakening compilation."""

import hashlib
import json

import bootstrap_expression as expression
from bootstrap_native import check
import bootstrap_observations as obs
from bootstrap_rebuild import digest, validate_view


def key(case):
    """A rejected body can only come from the literal, independent fixture driver."""
    [(path, source)] = case["files"]
    check(case["library"] == "sdk" and path == case["focus"] == "M.fai"
          and source.startswith("module M\n"), "invalid rejected source group")
    return digest([hashlib.sha256(source.encode()).hexdigest(), case["name"]])


def matches(case, rejected):
    return (bool(rejected) and case["library"] == "sdk" and case["focus"] == "M.fai"
            and len(case["files"]) == 1 and case["files"][0][1].startswith("module M\n")
            and key(case) in rejected)


def index(rows):
    result = {}
    for row in rows:
        check(row.get("rejected") is True and not row.get("error"), "expected an invalid program")
        identity = digest([row["source"], row["subject"]])
        check(identity not in result, "repeated rejected fixture")
        result[identity] = row
    check(len(result) == 3, "incomplete rejected fixture set")
    return result


def argument(typed, nodes, slot):
    [[binder, shape]] = typed["parameters"]
    obs.same("pattern parameter", ["bind", binder], shape)
    obs.same("pattern scrutinee", ["local", binder], nodes[slot])


def fallback(case, row, proof, nodes, root):
    check(case["expected"][1:] == [False, False] and case["name"] == "f",
          "different native recovery options")
    check(root[0] == "match" and len(nodes) == 3, "expected a Boolean match")
    _, scrutinee, [[pattern, body]] = root
    argument(row["typed"], nodes, scrutinee)
    obs.same("Boolean match", ["test", ["boolean", True]], pattern[1])
    obs.same("successful branch", ["constant", ["integer", 7]], nodes[body])
    obs.same("typed fallback", digest(row["typed"]), proof["typed"])
    obs.same("owned fallback", digest(row["definition"]), proof["owned"])
    obs.same("fallback instructions", digest(row["batch"]), proof["batch"])
    # Preserve original key order when reconstructing both transport digests.
    sent = {**row, "batch": json.loads(proof["request"])}
    obs.same("emitted fallback", row["batch"], sent["batch"])
    check(obs.instruction_bytes(sent).decode() == proof["request"], "different fallback request")
    obs.same("worker fallback", obs.worker_digest(sent), proof["worker"])
    obs.same("fallback behavior", (("if", ("Eq", ("arg", 0, 0), ("immediate", 3)),
                                   ("int", 7), ("trap",)), {}), expression.lowered(row["definition"]))
    function = row["batch"]["functions"][0]
    check(function["export"] is True, "expected the direct function first")
    obs.same("native fallback edges", [
        {"params": ["i64"], "ops": [], "exit": {"jump": [1, [0]]}},
        {"params": ["i64"], "ops": [{"const": ["i64", 3]}, {"bin": ["eq", 0, 1]}],
         "exit": {"branch": [2, [2, []], [3, []]]}},
        {"params": [], "ops": [{"const": ["i64", 7]}], "exit": {"return": [0]}},
        {"params": [], "ops": [], "exit": "trap"},
    ], function["blocks"])
    obs.same("fallback trap", 1, proof["ir"][0].count("trap user1"))
    return obs.backend(case, row)


def compare(case, proof):
    """Recheck the resolved body, typed control and measured lowering result after relocation."""
    row = proof["recovery"]
    identity = key(case)
    obs.same("rejected source", identity, digest([row["source"], row["subject"]]))
    check(proof["driver"]["rejected"].get(identity) == digest(row) and row["rejected"] is True,
          "unbound rejected fixture")
    typed = row["typed"]
    obs.same("rejected definition", ["M", case["name"]], typed["id"])
    check(typed["physical"] == "same" and not typed["globals"] and not typed["methods"],
          "unexpected rejected body dependencies")
    validate_view(case["name"], typed["source"])
    nodes = dict(typed["nodes"])
    params = typed["parameters"]
    arity = typed["source"]["signature"][0]
    check(len(nodes) == len(typed["nodes"]) and arity == len(params), "inconsistent rejected body")
    root = nodes[typed["root"]]
    if case["kind"] == "instructions":
        return fallback(case, row, proof, nodes, root)
    check(case["kind"] == "invalidCore" and case["name"] == "invalid" and arity in (0, 1)
          and "batch" not in row and "definition" not in row, "unexpected numeric recovery")
    [fn] = case["expected"]
    check(not fn["captures"] and len(fn["params"]) == arity, "different rejected arity")
    error = {"kind": "Error", "ty": "Error"}
    if arity == 0:
        obs.same("Rust expression placeholder", error, fn["body"])
        obs.same("expression placeholder", [[typed["root"], ["invalidInteger"]]], typed["nodes"])
        kind = "expression"
    else:
        kind = "pattern"
        binding = fn["body"]["kind"]["Let"]
        obs.same("Rust pattern scrutinee", {"kind": {"Local": fn["params"][0]}, "ty": "Int"}, binding["value"])
        obs.same("Rust pattern placeholder", error, binding["body"])
        check(root[0] == "match" and len(nodes) == 4, "expected a rejected match")
        _, scrutinee, arms = root
        [[pattern, left], [otherwise, right]] = arms
        argument(typed, nodes, scrutinee)
        obs.same("pattern placeholder", [["invalidInteger"], ["any"]], [pattern[1], otherwise[1]])
        obs.same("integer alternatives", [["constant", ["integer", 1]], ["constant", ["integer", 2]]],
                 [nodes[left], nodes[right]])
    obs.same("numeric lowering refusal", f"invalid integer {kind} reached lowering", row["lowering"])
    return {"invalidCore": 1}
