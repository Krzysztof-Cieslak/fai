"""Reconstruct constructor, option and lifetime facts from the compiler's physical field types."""

import hashlib
import json
import re

import bootstrap_rebuild as rebuild
from bootstrap_native import check
from bootstrap_observations import same


KINDS = {"constructorShape", "resourceFree"}


def source(case):
    check(case["origin"] == "crates/fai-rc/src/data_shapes.rs" and case.get("query") is True
          and case["library"] == "sdk" and case["kind"] in KINDS and case["name"] == "T"
          and case["test"].startswith("data_shapes::tests::") and case["focus"] == "M.fai"
          and len(case["files"]) == 1, "invalid data layout fixture")
    return "M." + case["name"]


def single(tags):
    return tags[0] if len(tags) == 1 else None


def shape(decl):
    """A scalar bit belongs to a declared Float, even in a generic constructor."""
    check(type(decl["arity"]) is int and decl["arity"] >= 0 and type(decl["hidden"]) is bool,
          "invalid union declaration")
    variants = decl["variants"]
    check(variants and len({v["name"] for v in variants}) == len(variants), "missing or duplicate constructor")
    boxed, immediate = [], []
    width = bits = 0
    for tag, variant in enumerate(variants):
        fields = variant["fields"]
        check(type(variant["tag"]) is int and variant["tag"] == tag and
              type(variant["width"]) is int and variant["width"] == len(fields), "invalid constructor ordinal or width")
        mask = sum(1 << i for i, ty in enumerate(fields[:64]) if ty == ["apply", "Float", []])
        check(type(variant["mask"]) is int and -(1 << 63) <= variant["mask"] < 1 << 63,
              "invalid scalar bitmap word")
        same("physical scalar slots", mask, variant["mask"] % (1 << 64))
        (boxed if fields else immediate).append(tag)
        width = max(width, len(fields))
        bits |= mask
    same("boxed tag", single(boxed), decl["boxed"])
    same("immediate tag", single(immediate), decl["immediate"])
    same("all alternatives boxed", not immediate, decl["alwaysBoxed"])
    if not boxed:
        return None
    # Rust's shape query precedes its separate resource-freedom proof.
    return {"max_tag": max(boxed), "max_fields": width, "scalars": bits, "resource_free": False,
            "boxed_tag": decl["boxed"], "immediate_tag": decl["immediate"], "always_boxed": decl["alwaysBoxed"]}


def plain(definitions, root):
    """Check every reachable alternative, including those beyond a recursive edge."""
    pending = [["apply", root, []]]
    visited = set()
    while pending:
        ty = pending.pop()
        if ty[0] == "parameter":
            return False
        check(ty[0] == "apply" and len(ty) == 3, "unsolved constructor type")
        _, name, args = ty
        if (name in {"List", "Array", "Prelude.Option"} and len(args) == 1) or name == "*" or name.startswith("#="):
            pending.extend(args)
            continue
        if args:
            return False
        if name in {"Int", "Float", "Bool", "Char", "Unit", "String", "Bytes"} or name in visited:
            continue
        decl = definitions.get(name)
        if not decl or decl["arity"] or decl["hidden"]:
            return False
        visited.add(name)
        for variant in decl["variants"]:
            pending.extend(variant["fields"])
    return True


def answer(case, layout):
    name = source(case)
    check(name in layout and all(key.startswith("M.") for key in layout), "wrong layout source")
    shapes = {key: shape(decl) for key, decl in layout.items()}
    for key, decl in layout.items():
        check(type(decl["plain"]) is bool, "missing resource proof")
        same("recursive resource traversal", plain(layout, key), decl["plain"])
    return shapes[name] if case["kind"] == "constructorShape" else layout[name]["plain"]


def verify(case, facts):
    measured = answer(case, facts["layout"])
    same("layout replay", measured, facts["answer"])
    same("Rust and Fai data facts", case["expected"], measured)
    return {case["kind"]: 1}


def option(definition):
    shape = definition["entry"]["signature"]
    same("option identity transports its input", [shape["result"]], shape["arguments"])
    return {"pointerOption": "A", "option": "B", "word": None, "int": None}[shape["result"]]


def verify_option(case, facts):
    check(case["origin"] == "crates/fai-core/src/niche.rs" and case.get("query") and
          case["test"].startswith("niche::tests::") and case["name"] == "probe", "invalid option fixture")
    view = facts["view"]
    same("option query type", facts["typed"], rebuild.digest(view))
    same("unchanged type under boxed control", facts["typed"], facts["control"]["typed"])
    head, name, parts = view["source"]["signature"][1]
    value, effect, result = parts
    same("typed option identity", ["apply", "->", value, ["apply", "!", []]], [head, name, result, effect])
    for mode, entry in (("default", facts), ("boxed", facts["control"])):
        definition, batch = entry["definition"], entry["instructions"]
        same("inspected option binding", ["M", "probe"], definition["id"])
        same("option ownership", entry["owned"], rebuild.digest(definition))
        same("option instructions", entry["batch"], rebuild.digest(batch))
        selected = option(definition)
        same("option representation", None if mode == "boxed" else facts["answer"], selected)
        direct, wrapper = batch["functions"]
        calls = [op["call"][0] for block in wrapper["blocks"] for op in block["ops"]
                 if isinstance(op, dict) and "call" in op]
        bridge = [call for call in calls if "niche" in call or call == direct["signature"]["name"]]
        expected = [direct["signature"]["name"]]
        if selected:
            same("recognized Prelude declaration", ["apply", "Prelude.Option"], value[:2])
            same("owned option input", [False], definition["entry"]["signature"]["borrowed"])
            letter = selected.lower()
            expected = [f"fai_std_to_niche_{letter}", *expected, f"fai_niche_{letter}_to_std"]
        same("first-class option conversions", expected, bridge)
    same("original option classification", case["expected"], facts["answer"])
    return {"optionLayout": 1, "optionBridges": 2}


def object_key(case, facts):
    check(case["origin"] == "crates/fai-core/src/fingerprint.rs" and case.get("query") and
          case["test"].startswith("fingerprint::tests::"), "invalid object-key fixture")
    identity = facts["identity"]
    check(re.fullmatch("[a-f0-9]{64}", identity), "invalid object producer")
    raw = facts["request"].encode()
    batch = json.loads(raw)
    same("fingerprinted instructions", facts["batch"], rebuild.digest(batch))
    same("object-key symbol", "M." + case["name"], facts["name"])
    same("compiled object contents", facts["object"], facts["artifact"])
    check(facts["hit"] is False and facts["memory"] is False, "expected a fresh database and empty cache")
    key = hashlib.sha256(b'["fai-object-v1","' + identity.encode() + b'",' + raw + b']').hexdigest()
    same("object-store key", key, facts["answer"])
    return {"objectKey": 1}


def key_relations(cases, observed):
    """The two compilers hash different IRs. Compare each equality relation within one producer."""
    check(len(cases) >= 2 and all(c["kind"] == "objectKey" for c in cases), "incomplete fingerprint test")
    facts = [row["evidence"] for row in observed]
    same("common compilation identity", 1, len({item["identity"] for item in facts}))
    for case, item in zip(cases, observed, strict=True):
        same("fingerprint observations", object_key(case, item["evidence"]), item["assertions"])

    def relations(keys):
        return [[key == other for other in keys] for key in keys]
    same("cross-database key relationships", relations([case["expected"] for case in cases]),
         relations([row["answer"] for row in facts]))
