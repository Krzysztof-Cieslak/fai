"""Recheck the complete type and classification used by a compiler unit assertion."""

import json
import re

from bootstrap_native import check
from bootstrap_observations import same
import bootstrap_ownership as ownership


KINDS = {"arrayRelease", "comparisonFields", "releaseFields", "structuralShape"}
ATOMS = {"Int", "Float", "Bool", "Unit", "String", "Bytes", "Char", "Array", "List"}


def identify(binary, case):
    if case["kind"] == "structuralShape":
        check(binary == "fai-rc" and case["origin"] == "crates/fai-rc/src/data_shapes.rs" and
              case["test"] == "data_shapes::tests::generic_structural_fields_can_arrive_as_raw_floats",
              "incorrect structural field fixture")
    else:
        check(binary == "fai-codegen" and case["kind"] in KINDS and
              case["origin"] == "crates/fai-codegen/src/emit.rs" and case["test"].startswith("emit::classifier_tests::"),
              "incorrect field classifier fixture")
    check(case["library"] == "type" and case.get("query") and len(case["files"]) == 1
          and case["files"][0][0] == case["focus"] == "type.json" and re.fullmatch("0|[1-9][0-9]?", case["name"]),
          "invalid type observation")


def tokens(case):
    items = json.loads(case["files"][0][1])
    check(isinstance(items, list) and 0 < len(items) <= 256 and
          all(isinstance(x, str) and re.fullmatch(r"[A-Za-z0-9_,.:]+", x) for x in items), "invalid type tokens")
    return items


def tree(items):
    stack = []

    def take(n):
        check(0 <= n <= len(stack), "not enough type operands")
        if not n:
            return []
        fields = stack[-n:]
        del stack[-n:]
        return fields

    for token in items:
        match token.split(":"):
            case ["var", index]:
                value = ["parameter", int(index)]
            case ["error"]:
                value = ["unresolved", 0]
            case ["apply"]:
                head, arg = take(2)
                check(head[0] == "apply", "application has no type constructor")
                value = ["apply", head[1], [*head[2], arg]]
            case ["arrow"]:
                left, right = take(2)
                value = ["apply", "->", [left, ["apply", "!", []], right]]
            case ["tuple", width]:
                check(int(width) >= 2, "invalid tuple width")
                value = ["apply", "*", take(int(width))]
            case ["closed", labels] | ["open", _, labels]:
                names = labels.split(",") if labels else []
                check(names == sorted(set(names)), "record labels must be in layout order")
                fields = take(len(names))
                opened = token.startswith("open:")
                if opened:
                    fields.append(["parameter", int(token.split(":")[1])])
                value = ["apply", ("#+" if opened else "#=") + labels, fields]
            case [name] if name in ATOMS or name.startswith("M."):
                value = ["apply", name, []]
            case _:
                raise ValueError(f"unexpected type token {token}")
        stack.append(value)
    check(len(stack) == 1, "extra type operands")
    return stack[0]


def project(case, row):
    ty = tree(tokens(case))
    same("unprojected input type", ty, row["type"])
    cap = int(case["name"])
    same("classification budget", cap, row["budget"])
    fields = []
    if ty[0] == "apply" and (ty[1] == "*" or ty[1].startswith("#=")):
        fields = list(map(ownership.field_class, ty[2]))
    count = sum(field != "immediate" for field in fields)
    same("release classes", fields if fields and count <= cap else None, row["release"])
    same("comparison classes", fields if fields and "dynamic" not in fields and len(fields) <= cap else None,
         row["comparison"])
    if case["kind"] == "arrayRelease":
        check(ty[:2] == ["apply", "Array"] and len(ty[2]) == 1 and row["storage"] in ("boxed", "leaf"),
              "invalid array classification")
        expected = ownership.parameter_class(ty, set())
        same("array child scan", expected, "arrayLeaf" if row["storage"] == "leaf" else "boxed")
        return [row["storage"] == "leaf", False]
    if case["kind"] == "structuralShape":
        check(ty[1] == "*" and row["release"] and all(t[0] == "parameter" for t in ty[2]),
              "expected generic structural fields")
        mask = sum(1 << i for i, field in enumerate(row["release"][:64]) if field == "dynamic")
        return {"max_tag": 0, "max_fields": len(fields), "scalars": mask, "resource_free": False,
                "boxed_tag": 0, "immediate_tag": None, "always_boxed": True}
    compare = case["kind"] == "comparisonFields"
    measured = row["comparison" if compare else "release"]
    names = {"immediate": "Immediate", "int": "Int" if compare else "Boxed", "uniform": "Boxed", "dynamic": "Dynamic"}
    return None if measured is None else [names[field] for field in measured]
