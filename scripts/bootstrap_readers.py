"""Run the Rust object readers on complete, independently emitted Fai ELF objects."""

import hashlib
import json
import re

import bootstrap_cases as cases
from bootstrap_differences import operations
import bootstrap_history as history
from bootstrap_native import check
import bootstrap_observations as observations
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import compiler


BINARY = "fai-tests::retained_images"
MODULES = ("compact_construction", "consume_fields", "data_projections", "temporary_decimal")

# An incoming token selects a different native entry for the same construction.
# The control must actually pass the original assertion, on the same sources.
# Each tuple records width, constructor ordinal and raw Float bitmap.
TOKENS = {
    "compact_construction::generic_wrapper_has_a_uniform_slot": (1, 0, 0),
    "compact_construction::list_cells_use_the_two_field_entry": (2, 1, 0),
    "compact_construction::a_generic_three_field_constructor_uses_uniform_words": (3, 1, 0),
    "compact_construction::constructing_a_four_field_record_uses_the_available_argument_registers": (4, 0, 0),
    "compact_construction::a_fifth_slot_keeps_the_general_constructor": (5, 0, 0),
    "compact_construction::extended_tags_use_the_general_entry": (1, 2048, 0),
    "compact_construction::a_float_slot_uses_the_scalar_descriptor": (2, 0, 1),
    "compact_construction::a_four_field_value_with_raw_float_storage_keeps_its_descriptor": (4, 0, 1),
}

ALTERNATIVES = {
    "compact_construction::single_threaded_construction_retains_inline_allocation": "pair-wrapper",
    "compact_construction::updating_a_four_field_record_uses_the_available_argument_registers": "field-update",
    "consume_fields::a_borrowed_triple_cannot_transfer_its_integer_boxes": "owned-triple",
    "consume_fields::a_mixed_arity_union_has_a_complete_transfer_on_its_widest_arm": "borrowed-union",
    "consume_fields::a_uniform_constructor_payload_can_transfer": "borrowed-constructor",
    "consume_fields::nonconcurrent_code_retains_inline_field_moves": "shared-transfer",
    "data_projections::concurrent_field_dup_uses_the_biased_runtime": "singleton-transfer",
}


def selected(available, images):
    names = {name for name in available if name.partition("::")[0] in MODULES}
    edits = {f"{key}::{test}" for key in MODULES for test in history.EXTRA.get(key, ())}
    edits.update({"compact_construction::a_comment_edit_preserves_the_constructor_object",
                  "consume_fields::a_comment_edit_preserves_the_consuming_object"})
    check(edits <= names and not edits.intersection(images), "missing or duplicated object edit")
    readers = names - edits - set(images)
    check((TOKENS.keys() | ALTERNATIVES.keys()) <= readers, "missing reviewed object readers")
    return sorted(readers)


def sources(root):
    return {name: rebuild.regular(root / f"crates/fai-tests/tests/{name}.rs").read_text(encoding="utf-8")
            for name in MODULES}


def failure_sites(text, sources):
    """Require the original predicate, its location inside the test, and exactly one failure."""
    failed = {}
    pattern = r"^thread '([^']+)'(?: \(\d+\))? panicked at (.*?):(\d+):(\d+):\nassertion failed: (.+)$"
    for test, path, line, column, predicate in re.findall(pattern, text, re.M):
        module, leaf = test.split("::")
        same("object assertion source", f"crates/fai-tests/bootstrap/../tests/{module}.rs", path)
        lines = sources[module].splitlines()
        index = int(line) - 1
        check(test not in failed and 0 < index < len(lines) and column == "5",
              "repeated or unlocated object assertion failure")
        same("original object predicate", f"    assert!({predicate});", lines[index])
        header = next((s for s in reversed(lines[:index]) if s.startswith("fn ")), None)
        same("object reader name", f"fn {leaf}() {{", header)
        failed[test] = [int(line), predicate]
    same("object assertion panic count", len(failed), text.count("panicked at "))
    same("reviewed object differences", sorted(TOKENS.keys() | ALTERNATIVES.keys()), sorted(failed))
    return failed


def contents(value):
    check(isinstance(value, list) and all(type(byte) is int and 0 <= byte <= 255 for byte in value),
          "invalid object bytes")
    data = bytes(value)
    check(len(data) >= 64 and data.startswith(b"\x7fELF\x02\x01\x01") and data[16:20] == b"\x01\0\x3e\0",
          "expected a little-endian x86-64 ELF relocatable object")
    return data


def inspected(case, result):
    [item] = result["observations"]
    same("object reader input", rebuild.digest(case), item["input"])
    same("object reader assertion", {"emittedObject": 1}, item["assertions"])
    facts = item["evidence"]
    history.check_object(facts)
    mode, original = case["expected"]
    actual, answer = facts["answer"]
    check(type(actual) is bool and actual is mode, "changed object reader execution mode")
    contents(original)
    data = contents(answer)
    same("object bytes supplied to libtest", facts["object"], hashlib.sha256(data).hexdigest())
    view = facts["reader"]
    for key, label in (("batch", "batch"), ("typed", "typed"), ("owned", "definition")):
        same(f"inspected {label}", facts[key], rebuild.digest(view[label]))
    source = dict(case["files"])[case["focus"]]
    module = re.search(r"(?m)^module ([A-Za-z][\w']*)\s*$", source)
    check(module and not facts["generated"] and case["name"], "unexpected object compilation scope")
    identity = [module[1], case["name"]]
    same("typed object identity", identity, view["typed"]["id"])
    same("owned object identity", identity, view["definition"]["id"])
    batch = view["batch"]
    shape = view["definition"]["entry"]["signature"]
    observations.verify_signature(".".join(identity), shape, batch)
    check(batch["settings"]["pic"] is True and batch["target"] == "x86_64-unknown-linux-gnu"
          and batch["functions"][0]["export"] and batch["functions"][0]["signature"]["name"].encode() in data,
          "object does not contain its inspected native entry")
    return view


def evaluations(entry, op):
    return [s for b in entry["blocks"] for s in b["steps"] if s[0] == "eval" and s[3][0] == op]


def construction(view, layout, token):
    width, tag, mask = layout
    entry = view["definition"]["entry"]
    same("incoming storage class", width if token else None, entry["signature"]["reuse"])
    [step] = evaluations(entry, "make")
    same("terminal constructor", [["make", tag], width, "incoming" if token else None],
         [step[3], len(step[4]), step[5]])
    direct = view["batch"]["functions"][0]
    blocks = direct["blocks"]
    if width <= 4 and tag <= 2047 and not mask:
        symbol = ("fai_reuse_compact" if token else "fai_make_compact") + str(width)
        arity = width + 1 + int(token)
        header = -(1 << 63) + (width << 59) + (tag << 40) + 1
        check(["i64", header] in operations(blocks, "const") and not operations(blocks, "stackStore"),
              "compact fields must follow their exact header in registers")
    else:
        symbol = ("fai_reuse" if token else "fai_make_data") + ("_scalar" if mask else "")
        arity = 3 + int(token) + int(bool(mask))
        same("field array offsets", list(range(0, 8 * width, 8)),
             [op[2] for op in operations(blocks, "stackStore")])
        same("extended constructor metadata", [["i64", tag], ["i64", width]], operations(blocks, "const")[-2:])
        if mask:
            [descriptor] = [d for d in view["batch"]["data"] if d["name"] == f"scalar_fields_{mask}"]
            check(descriptor["name"] in operations(blocks, "address") and not descriptor["writable"]
                  and bytes(descriptor["bytes"]) == b"".join(w.to_bytes(8, "little") for w in (5, mask, 0, 0)),
                  "lost Float descriptor")
    [args] = [args for name, args in operations(blocks, "call") if name == symbol]
    same("native argument count", arity, len(args))
    return symbol


def alternative(key, view):
    entry = view["definition"]["entry"]
    shape = entry["signature"]
    direct, bridge, *_ = view["batch"]["functions"]
    blocks = direct["blocks"]
    calls = operations(blocks, "call")
    symbols = [name for name, _ in calls]
    if key == "pair-wrapper":
        same("unboxed pair", ["fields", 2], shape["result"])
        same("return both original arguments", [[0, 1]], operations_exit(blocks, "return"))
        same("wrapper reconstruction", [direct["signature"]["name"], "fai_make_compact2"],
             [name for name, _ in operations(bridge["blocks"], "call")])
        check(not calls and evaluations(entry, "pack"), "unexpected direct pair construction")
    elif key == "field-update":
        [step] = evaluations(entry, "update")
        same("fourth field", [["update", 3], [0, 1], None], step[3:])
        same("tagged field offset", [["i64", 7]], operations(blocks, "const"))
        same("consume record and value", [["fai_record_update", [0, 2, 1]]], calls)
    elif key in {"borrowed-constructor", "borrowed-union"}:
        sizes = [1] if key == "borrowed-constructor" else [2, 3]
        same("borrowed parameter", [True], shape["borrowed"])
        slots = [["field", i, n] for n in sizes for i in range(n)]
        same("borrowed projections", slots, [s[3] for s in evaluations(entry, "field")])
        check(symbols.count("fai_data_field") == sum(sizes) and "fai_take_fields" not in symbols,
              "borrowed fields need independent references")
    else:
        width, owner = {"owned-triple": (3, 0), "shared-transfer": (2, 1), "singleton-transfer": (1, 0)}[key]
        same("consumed parameter", False, shape["borrowed"][owner])
        same("complete ordered transfer", [["field", i, width] for i in range(width)],
             [s[3] for s in evaluations(entry, "field")])
        same("one runtime transfer", [[owner]], [args for name, args in calls if name == "fai_take_fields"])
        same("transferred field offsets", [8 * i for i in range(1, width + 1)],
             [offset for _, base, offset in operations(blocks, "load") if base == owner][:width])
        check("fai_data_field" not in symbols, "a transferred slot was also acquired")
        if key == "owned-triple":
            check("fai_string_append_int_raw" in symbols and len(evaluations(entry, "unbox")) == 2,
                  "integer fields must be decoded after transfer")


def operations_exit(blocks, key):
    return [b["exit"][key] for b in blocks if isinstance(b["exit"], dict) and key in b["exit"]]


def review(group, results, controls):
    same("object readers", sorted(group), sorted(results))
    same("object reader controls", sorted(TOKENS), sorted(controls))
    cases.inventory({BINARY: group}, {BINARY: results})
    cases.inventory({BINARY: {name: group[name] for name in TOKENS}}, {BINARY: controls})
    different = {}
    for test, requests in group.items():
        [case] = requests
        check(case["kind"] == "emittedObject" and case["query"] and case["test"] == test,
              "unexpected object request")
        result = results[test]
        view = inspected(case, result)
        failed = test in TOKENS or test in ALTERNATIVES
        same("original object reader result", not failed, result["queryAssertions"])
        if test in TOKENS:
            control = controls[test]
            check(control["queryAssertions"] is True, "disabled token assertion failed")
            before = construction(view, TOKENS[test], True)
            other = inspected(case, control)
            after = construction(other, TOKENS[test], False)
            same("control input types", view["typed"], other["typed"])
            same("control signature", {**view["definition"]["entry"]["signature"], "reuse": None},
                 other["definition"]["entry"]["signature"])
            check(control["observations"][0]["evidence"]["object"] != result["observations"][0]["evidence"]["object"],
                  "unchanged token control")
            different[test] = [before, after]
        elif failed:
            alternative(ALTERNATIVES[test], view)
            different[test] = ALTERNATIVES[test]
    return {"count": len(group), "passed": len(group) - len(different), "differences": different,
            "controls": len(controls), "inputs": rebuild.digest(group), "results": rebuild.digest(results),
            "noTokens": rebuild.digest(controls)}


def run(root, tools, oracle, binary, directory, images):
    names = selected(cases.list_tests(binary, properties=True), images)
    directory.mkdir()
    reference = directory / "reference"
    identity = compiler.file_digest(binary)
    cases.run_tests(root, BINARY, binary, reference, names)
    group = cases.read_cases(reference, BINARY, names)
    results = cases.run(root, tools, oracle, {BINARY: binary}, {BINARY: group}, directory)
    controls = directory / "no-tokens"
    controls.mkdir()
    subset = {test: group[test] for test in TOKENS}
    other = cases.run(root, tools, oracle, {BINARY: binary}, {BINARY: subset}, controls, control="no-tokens")
    summary = review(group, results[BINARY], other[BINARY])
    source = sources(root)
    log = directory / (BINARY + "-assertions") / "stdout"
    failures = failure_sites(log.read_text(encoding="utf-8"), source)
    rebuild.write(directory / "failures.json", {"sources": source, "sites": failures})
    same("object reader binary", identity, compiler.file_digest(binary))
    return {**summary, "executable": identity, "compiler": compiler.file_digest(tools.candidate),
            "names": names, "failures": rebuild.digest(failures)}
