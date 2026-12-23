"""Verify the precise code and ownership choices behind differing Rust assertions."""

from collections import Counter
import re

import bootstrap_expression as expression
from bootstrap_native import check
from bootstrap_observations import same
import bootstrap_rebuild as rebuild


# The default result stays "different". These checks describe the alternative
# on the same source and emitted function, independently of a passing control.
CASES = {
    "tests::a_nullary_float_initializer_returns_bits_without_a_temporary_box": "float-return",
    "tests::concurrent_array_push_checks_the_count_atomically_and_writes_a_spare_slot": "word-append",
    "tests::concurrent_array_set_guards_the_index_and_local_owner_before_storing": "float-store",
    "tests::concurrent_three_field_construction_uses_four_arguments": "reuse-three",
    "tests::concurrent_four_field_construction_respects_the_argument_register_budget": "reuse-four",
    "tests::generic_local_drops_test_the_immediate_tag_before_calling_runtime": "tag-and-header",
    "tests::scalar_tree_search_updates_only_the_retained_root_count": "borrowed-root",
    "tests::single_buffer_loops_keep_layout_predicates_local": "one-descriptor",
    "tests::tagged_division_retains_only_its_real_fallback_return": "raw-row-offset",
    "borrow_slots::tests::releasing_the_parent_before_the_field_keeps_release_order": "borrowed-slot",
    "tests::reused_binding_is_duplicated_once": "raw-sum",
}


# Rust libtest reports the caller's location for a tracked helper. Check the
# assertion (or that helper's call) inside the named test so that two predicates
# using the same printed IR cannot silently trade places.
CODEGEN = "crates/fai-codegen/src/tests.rs"
REUSE = "crates/fai-tests/tests/reuse.rs"
SITES = {
    "float-return": (CODEGEN, 'assert!(ir.contains("bitcast.f64"),'),
    "word-append": (CODEGEN, 'assert_eq!(ir.matches("store.i64").count(), 2,'),
    "float-store": (CODEGEN, 'assert_eq!(ir.matches("store.i64").count(), 1,'),
    "reuse-three": (CODEGEN, 'assert!(ir.contains("= (i64, i64, i64, i64) -> i64"),'),
    "reuse-four": (CODEGEN, 'assert!(ir.contains("= (i64, i64, i64, i64, i64) -> i64"),'),
    "tag-and-header": (CODEGEN, 'assert_eq!(ir.matches("band_imm").count(), 2,'),
    "borrowed-root": (CODEGEN, 'assert_eq!(ir.lines().filter(|line| line.trim_start().starts_with("store")).count(), 1,'),
    "one-descriptor": (CODEGEN, 'assert_eq!(reads, 2,'),
    "borrowed-slot": ("crates/fai-rc/src/borrow_slots.rs", 'assert!(out.contains("(field 1"),'),
    "reuse_tests::record_update_copies_when_shared": ("crates/fai-codegen/src/reuse_tests.rs",
                                                       "assert_eq!(s - u, 1,"),
    "tests::record_update_copies_a_shared_record": (CODEGEN, "assert_eq!(allocs_s - allocs_u, 1,"),
    "record_update_shared_copies_once": (REUSE, "assert_eq!(s - u, 1,"),
    "reuse_skips_a_differently_sized_prefix_constructor": (REUSE, "assert_eq!(shared - unique, 1,"),
    "repeated_chunk_folds_keep_constant_storage": ("crates/fai-tests/tests/perceus_space.rs",
                                                    'bounded_reuse("chunks", |n| n * 10);'),
}


def assertion_sources(root):
    return {path: rebuild.regular(root / path).read_text(encoding="utf-8")
            for path in sorted({path for path, _ in SITES.values()})}


def failure_site(test, text, sources):
    """Find a single failure in its original test and verify the executed predicate."""
    label = CASES.get(test, test)
    check(label in SITES, f"{test}: unreviewed Rust failure")
    path, predicate = SITES[label]
    pattern = rf"^thread '{re.escape(test)}'(?: \(\d+\))? panicked at (.+):(\d+):(\d+):$"
    locations = re.findall(pattern, text, re.M)
    check(len(locations) == 1 and locations[0][0] == path, f"{test}: missing or ambiguous Rust failure site")
    _, line, column = locations[0]
    line, column = int(line), int(column)
    lines = sources[path].splitlines()
    check(0 < line <= len(lines) and column > 0, f"{test}: invalid Rust assertion location")
    leaf = test.split("::")[-1]
    header = f"fn {leaf}() {{"
    start = next((s.strip() for s in reversed(lines[:line - 1]) if s.lstrip().startswith("fn ")), None)
    check(start == header, f"{test}: failure in a different Rust function")
    statement = lines[line - 1]
    check(column == len(statement) - len(statement.lstrip()) + 1, f"{test}: different assertion column")
    actual = " ".join(s.strip() for s in lines[line - 1:line + 4]).replace("!( ", "!(")
    check(actual.startswith(predicate), f"{test}: different Rust predicate: {actual[:120]}")
    return {"file": path, "line": line, "column": column, "predicate": predicate}


def failure_sites(directory, results, sources):
    """Pair each failed replay with its libtest log; comparison-only differences have no such log."""
    sites = {}
    for binary, tests in results.items():
        for kind, folder in (("instructionAssertions", "replayed-instructions"),
                             ("originalAssertions", "replayed-assertions"),
                             ("queryAssertions", binary + "-assertions")):
            failed = [test for test, item in tests.items() if item.get(kind) is False]
            if not failed:
                continue
            log = rebuild.regular(directory / folder / "stdout").read_text(encoding="utf-8")
            for test in failed:
                key = f"{binary}::{test}"
                check(key not in sites, f"{key}: multiple failed assertions")
                sites[key] = {**failure_site(test, log, sources), "kind": kind}
    return sites


def retain(case, row, proof):
    if case["test"] in CASES and case["kind"] in {"instructions", "slotAccess", "ownershipGraph"}:
        return {**proof, "comparison": {"definition": row["definition"], "batch": row["batch"]}}
    return proof


def operations(blocks, name):
    return [op[name] for block in blocks for op in block["ops"] if isinstance(op, dict) and name in op]


def array_store(blocks, append):
    """The typed store operand is a block parameter even when the IR printer omits its type."""
    stores = operations(blocks, "store")
    same("array field offsets", [32, 24] if append else [32], [offset for _, _, offset in stores])
    [fast] = [i for i, block in enumerate(blocks) if operations([block], "store")]
    value = stores[0][0]
    same("array element type", "i64" if append else "f64", blocks[fast]["params"][value])
    [guard] = [block for block in blocks if operations([block], "atomicLoad")]
    [owner] = operations([guard], "atomicLoad")
    test = guard["exit"]["branch"]
    same("unique array branch", fast, test[1][0])
    slow = blocks[test[2][0]]
    same("array fallback", ["fai_array_push"] if append else ["fai_box_float", "fai_array_set"],
         [name for name, _ in operations([slow], "call")])
    n = len(guard["params"])
    index = guard["ops"].index({"atomicLoad": owner})
    unique = n + index + 1
    check(owner == n - 1 and guard["ops"][index + 1] == {"imm": ["eq", unique - 1, 1]},
          "missing single-owner check")
    if append:
        final = n + len(guard["ops"]) - 1
        check(guard["ops"][-2]["bin"][0] == "ult" and guard["ops"][-1] == {"bin": ["and", unique, final - 1]}
              and test[0] == final, "room and ownership checks")
        same("appended length", [1, 24], stores[1][1:])
    else:
        same("store condition", unique, test[0])
        [bounds] = [b for b in blocks if any(op[0] == "ult" for op in operations([b], "bin"))]
        _, yes, no = bounds["exit"]["branch"]
        same("bounds before ownership", guard, blocks[yes[0]])
        same("out-of-bounds trap", "trap", blocks[no[0]]["exit"])
        same("out-of-bounds diagnostic", [["fai_array_index_panic", []]], operations([blocks[no[0]]], "call"))


def guarded_drops(blocks):
    """Follow each discarded value from the tag check through its own header to the drop."""
    tags = [block for block in blocks if any(op == "and" and n == 1
                                           for op, _, n in operations([block], "imm"))]
    check(len(tags) == len(operations(blocks, "atomicLoad")) == len(operations(blocks, "call")) == 2,
          "missing generic release guards")
    for tag in tags:
        [_, slot, _], compare = operations([tag], "imm")
        same("immediate check", ["ne", len(tag["params"]), 0], compare)
        flag, done, pointer = tag["exit"]["branch"]
        same("immediate branch", len(tag["params"]) + 1, flag)
        header = blocks[pointer[0]]
        acquired = pointer[1].index(slot)
        same("guarded header", [acquired], operations([header], "atomicLoad"))
        first = len(header["params"])
        same("immortal flag check", [["and", first, 1 << 38], ["ne", first + 1, 0]],
             operations([header], "imm"))
        flag, skip, release = header["exit"]["branch"]
        same("immortal branch", first + 2, flag)
        same("skip immortal release", done[0], skip[0])
        same("discarded generic owner", [["fai_drop", [release[1].index(acquired)]]],
             operations([blocks[release[0]]], "call"))


def alternative(label, definition, batch, case):
    entry = definition["entry"]
    shape = entry["signature"]
    blocks = batch["functions"][0]["blocks"]
    calls = operations(blocks, "call")
    symbols = [name for name, _ in calls]
    if label == "float-return":
        same("raw Float return", "float", shape["result"])
        [[symbol, args]] = calls
        [decl] = [row for row in batch["imports"] if row["name"] == symbol]
        check(not args and not decl["params"] and decl["returns"] == ["f64"]
              and not operations(blocks, "load") and not operations(blocks, "bitcast"),
              "expected a direct unboxed Float initializer")
    elif label in {"word-append", "float-store"}:
        array_store(blocks, label == "word-append")
    elif label in {"reuse-three", "reuse-four"}:
        width = 3 if label == "reuse-three" else 4
        same("incoming token size", width, shape["reuse"])
        same("token, header and fields", [[f"fai_reuse_compact{width}", [width, width + 1, *range(width)]]], calls)
        same("token parameter", [*range(1, width + 1), 0], blocks[0]["exit"]["jump"][1])
        check(not operations(blocks, "stackStore"), "unexpected field spill")
    elif label == "tag-and-header":
        guarded_drops(blocks)
    elif label == "borrowed-root":
        root = entry["parameters"][1]
        same("borrowed tree parameter", [False, True], shape["borrowed"])
        same("tree root", root, entry["tree"])
        branches = [b["exit"][1][1] for b in entry["blocks"] if b["exit"][0] == "recur"]
        check(len(set(branches)) == 2 and set(entry["cursors"]) == {root, *branches}
              and set(entry["cursors"]) <= set(entry["loans"]) and symbols.count("fai_data_peek") == 2
              and not operations(blocks, "store"), "tree search must borrow both descendants")
    elif label == "one-descriptor":
        [site] = [i for i, b in enumerate(blocks) if "FAI_FLOAT_ARRAY_DESC" in operations([b], "address")]
        loads = [load for load in operations(blocks, "load") if load[2] == 8]
        check(site > 1 and len(loads) == 1 and loads[0] in operations([blocks[site]], "load")
              and any(b["exit"][0] == "recur" for b in entry["blocks"]),
              "a single descriptor test must stay in the loop")
    elif label == "raw-row-offset":
        same("row division ABI", [["int", "word", "int"], "int"], [shape["arguments"], shape["result"]])
        faults = [b for b in blocks if b["exit"] == "trap"]
        check(len(faults) == 1 and operations(faults, "call") == [["fai_int_div", [0, 0]]]
              and sum(bool(b["exit"].get("return")) for b in blocks if isinstance(b["exit"], dict)) == 1
              and any(op[0] == "div" for op in operations(blocks, "bin")), "missing raw division or fault")
    elif label == "borrowed-slot":
        same("borrowed parent", [True], shape["borrowed"])
        same("only the surviving field is acquired", ["fai_data_field"], symbols)
        same("first field", [["field", 0, 2]], [s[3] for b in entry["blocks"] for s in b["steps"]
                                               if s[0] == "eval" and s[3][0] == "field"])
    elif label == "raw-sum":
        original, actual = [], []
        same("arithmetic graph", expression.reference(case["expected"][1], original),
             expression.lowered(definition, actual))
        same("one reference duplication", [[0, "dup", ["IntAdd", ["arg", 0, 0], ["int", 1]]]], original)
        same("raw register ownership", [], actual)
        [block] = entry["blocks"]
        [first, second] = [s for s in block["steps"] if s[0] == "eval" and s[3] == ["arithmetic", "+"]]
        check(dict(entry["registers"])[first[1]] == "int" and second[4] == [first[1], first[1]] and not calls,
              "expected one raw sum reused twice")
    else:
        raise ValueError(f"unreviewed compiler difference: {label}")


def verify(inputs, result):
    """Read the saved native inputs again. Never turn a failed assertion into a pass."""
    selected = [(case, item) for case, item in zip(inputs, result["observations"], strict=True)
                if "comparison" in item.get("evidence", {})]
    check(len(selected) == 1, "a differing assertion needs one verified code alternative")
    [(case, item)] = selected
    label = CASES[case["test"]]
    deltas = [event["difference"]["observation"] for event in result["observations"] if "difference" in event]
    expected = {"raw-row-offset": "ABI", "raw-sum": "ordered count operations",
                "borrowed-slot": "projection access"}.get(label)
    same("reason for the difference", [expected] if expected else [], deltas)
    if case["kind"] == "instructions":
        same("outcome of the original IR assertion", label == "raw-row-offset", result["instructionAssertions"])
    if label == "borrowed-slot":
        same("outcome of the original slot assertion", False, result["queryAssertions"])
    proof = item["evidence"]
    comparison = proof["comparison"]
    definition, batch = comparison["definition"], comparison["batch"]
    same("compared definition", case["name"], definition["id"][-1])
    same("comparison ownership", proof["owned"], rebuild.digest(definition))
    same("comparison instructions", proof["batch"], rebuild.digest(batch))
    alternative(label, definition, batch, case)
    return label


def reviewed(corpus, results):
    counts = Counter()
    for binary, tests in results.items():
        for test, result in tests.items():
            if result["status"] == "different":
                if "no-static" in result.get("controls", {}):
                    # The successful control has already checked both measured
                    # allocation intervals and the original result values.
                    key = "originalAssertions" if binary == "fai-codegen" else "queryAssertions"
                    check(result[key] is False and all("difference" not in item for item in result["observations"]),
                          "unexpected failure in a permanent-data comparison")
                    counts["permanent-data"] += 1
                else:
                    counts[verify(corpus[binary][test], result)] += 1
    return dict(counts)
