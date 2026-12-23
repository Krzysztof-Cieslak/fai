"""Verify the precise code and ownership choices behind differing Rust assertions."""

from collections import Counter
import hashlib
import re

import bootstrap_expression as expression
import bootstrap_mutual as mutual
import bootstrap_ownership as ownership
from bootstrap_native import check
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import bootstrap_tail as tail


# The default result stays "different". These checks describe the alternative
# on the same source and emitted function, independently of a passing control.
CASES = {
    "tests::a_nullary_float_initializer_returns_bits_without_a_temporary_box": "float-return",
    "tests::concurrent_array_push_checks_the_count_atomically_and_writes_a_spare_slot": "word-append",
    "tests::concurrent_array_set_guards_the_index_and_local_owner_before_storing": "float-store",
    "tests::concurrent_three_field_construction_uses_four_arguments": "reuse-three",
    "tests::concurrent_four_field_construction_respects_the_argument_register_budget": "reuse-four",
    "tests::generic_list_head_needs_no_scalar_descriptor": "uniform-head",
    "tests::generic_local_drops_test_the_immediate_tag_before_calling_runtime": "tag-and-header",
    "tests::scalar_tree_search_updates_only_the_retained_root_count": "borrowed-root",
    "tests::single_buffer_loops_keep_layout_predicates_local": "one-descriptor",
    "tests::tagged_division_retains_only_its_real_fallback_return": "raw-row-offset",
    "borrow_slots::tests::releasing_the_parent_before_the_field_keeps_release_order": "borrowed-slot",
    "tests::reused_binding_is_duplicated_once": "raw-sum",
    "cases::trmc_nested_two_deep_exact_shape": "inner-list-reuse",
    "cases::lenpres_map_does_not_preserve": "mapped-length",
    mutual.LAMBDA: "reduced-lambda",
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
    "uniform-head": (CODEGEN, 'assert!(!ir.lines().any(|line| line.contains("load") && line.contains("+8")),'),
    "tag-and-header": (CODEGEN, 'assert_eq!(ir.matches("band_imm").count(), 2,'),
    "borrowed-root": (CODEGEN, 'assert_eq!(ir.lines().filter(|line| line.trim_start().starts_with("store")).count(), 1,'),
    "one-descriptor": (CODEGEN, 'assert_eq!(reads, 2,'),
    "borrowed-slot": ("crates/fai-rc/src/borrow_slots.rs", 'assert!(out.contains("(field 1"),'),
    "mapped-length": ("crates/fai-rc/src/cases.rs", "assert_eq!(lenpres_sig("),
    "reduced-lambda": ("crates/fai-rc/src/cases.rs", 'assert!(groups.is_empty(), "a member with a lambda is not flattened:'),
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
    if case["kind"] == "lengths" and CASES.get(case["test"]) == "mapped-length":
        return {**proof, "comparison": {key: row[key] for key in
                                       ("definition", "batch", "generated", "resultBounds")}}
    if case["test"] in CASES and case["kind"] in {"instructions", "slotAccess", "ownershipGraph"}:
        return {**proof, "comparison": {"definition": row["definition"], "batch": row["batch"]}}
    return proof


def operations(blocks, name):
    return [op[name] for block in blocks for op in block["ops"] if isinstance(op, dict) and name in op]


def map_loop(fn, reuse):
    """Follow the cursor, source and destination through one complete iteration."""
    cursor, stop, source, dest = fn["parameters"]
    blocks = {b["label"]: b for b in fn["blocks"]}
    check(len(blocks) == len(fn["blocks"]) == 3 and 0 in blocks, "unexpected map loop blocks")
    start = blocks[0]
    [test] = start["steps"]
    again, done = start["exit"][2:]
    same("map loop condition", ["branch", test[1]], start["exit"][:2])
    check({0, again, done} == blocks.keys(), "invalid map branch targets")
    same("map iteration limit", [["compare", "<"], [cursor, stop]], test[3:5])
    same("completed destination", [[], ["return", dest]], [blocks[done]["steps"], blocks[done]["exit"]])
    body = blocks[again]
    read, one, advance, double, write = body["steps"]
    check(all(s[0] == "eval" and s[-1] is None for s in [test, *body["steps"]]),
          "unexpected map ownership operation")
    load, store = ("takeSlot", "putSlot") if reuse else ("get", "pushReserved")
    same("read current slot", [["native", [load, "int", "proven"]], [dest if reuse else source, cursor]],
         read[3:5])
    same("cursor step", [["literal", 1], []], one[3:5])
    same("next cursor", [["arithmetic", "+"], [cursor, one[1]]], advance[3:5])
    same("double the element", [["arithmetic", "+"], [read[1], read[1]]], double[3:5])
    args = [dest, cursor, double[1]] if reuse else [dest, double[1]]
    same("write mapped element", [["native", [store, "int", "proven"]], args], write[3:5])
    same("map back edge", ["recur", [advance[1], stop, source, write[1]]], body["exit"])


def map_entry(caller, loop, name, reuse):
    """Check that the caller uses the measured loop, including its array-length stores."""
    [entry] = loop["functions"]
    signature = entry["signature"]
    prefix = "ff_" + hashlib.sha256(name.encode()).hexdigest()
    expected = prefix + ("_ii_v_v" if reuse else "_iibv_v")
    same("map loop entry", {"name": expected, "params": ["i64"] * (3 if reuse else 4), "returns": ["i64"]},
         signature)
    same("map loop import", [signature], [s for s in caller["imports"] if s["name"].startswith("ff_")])
    calls = operations(caller["functions"][0]["blocks"], "call")
    same("map loop call", [expected], [n for n, _ in calls if n.startswith("ff_")])
    # The element area begins at byte 32. Only the fresh builder advances
    # the initialized length at byte 24; a slot take and restore leave it alone.
    offsets = [offset for _, _, offset in operations(entry["blocks"], "store")]
    same("map array writes", [32, 32] if reuse else [32, 24], offsets)


def map_control(inputs, ordinary, control):
    """Distinguish a length-preserving slot replacement from a fresh builder."""
    [case] = inputs
    check(case["expected"] == [] and case["kind"] == "lengths" and case["name"] == "double",
          "unexpected map length reference")
    same("map assertion outcomes", [False, True], [ordinary["queryAssertions"], control["queryAssertions"]])
    same("map source type", ordinary["observations"][0]["evidence"]["typed"],
         control["observations"][0]["evidence"]["typed"])
    root = {"ResultLen": 4294967295}
    source = {"LenParam": 0}
    pairs = [[4294967295, 0]]
    for result, reuse in ((ordinary, True), (control, False)):
        [item] = result["observations"]
        proof = item["evidence"]
        view = proof["comparison"]
        same("length query answer", pairs if reuse else [], proof["answer"])
        same("source and result bounds", [[source, root, 0], [root, source, 0]] if reuse else [["Zero", root, 0]],
             view["resultBounds"])
        same("map length difference", {"observation": "lengths", "expected": [], "actual": pairs}
             if reuse else None, item.get("difference"))
        same("map caller", proof["owned"], rebuild.digest(view["definition"]))
        same("map instructions", proof["batch"], rebuild.digest(view["batch"]))
        same("measured map binding", ["M", case["name"]], view["definition"]["id"])
        [name] = view["generated"]
        same("map loop selection", [name], list(proof["generated"]))
        loop = view["generated"][name]
        check(name.startswith("M.double$loop$") and name == ".".join(loop["definition"]["id"]),
              "unexpected generated map owner")
        for key, data in (("owned", "definition"), ("batch", "batch")):
            same("map loop " + key, proof["generated"][name][key], rebuild.digest(loop[data]))
        entry = view["definition"]["entry"]
        [block] = entry["blocks"]
        zero, size, stage, call = [s for s in block["steps"] if s[0] == "eval"]
        [xs] = entry["parameters"]
        same("initial cursor", ["literal", 0], zero[3])
        same("source length", [["native", ["length"]], [xs]], size[3:5])
        same("private array", [["native", ["unique"]], [xs]] if reuse else
             [["native", ["reserve"]], [size[1]]], stage[3:5])
        same("map call", [["call", loop["definition"]["id"]],
                          [zero[1], size[1], zero[1] if reuse else xs, stage[1]]], call[3:5])
        same("returned array", ["return", call[1]], block["exit"])
        same("map buffer owner", [name] if reuse else [], sorted(ownership.exclusive_calls(entry)))
        map_loop(loop["definition"]["entry"], reuse)
        map_entry(view["batch"], loop["batch"], name, reuse)


def borrowed_root(entry, blocks):
    root = entry["parameters"][1]
    same("borrowed tree parameter", [False, True], entry["signature"]["borrowed"])
    same("tree root", root, entry["tree"])
    branches = [b["exit"][1][1] for b in entry["blocks"] if b["exit"][0] == "recur"]
    symbols = [name for name, _ in operations(blocks, "call")]
    check(len(set(branches)) == 2 and set(entry["cursors"]) == {root, *branches}
          and set(entry["cursors"]) <= set(entry["loans"]) and symbols.count("fai_data_peek") == 2
          and not operations(blocks, "store"), "tree search must borrow both descendants")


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


def uniform_head(entry, blocks):
    """Distinguish the first compact cons slot from an extended descriptor at the same offset."""
    same("owned fallback and borrowed list", [False, True], entry["signature"]["borrowed"])
    fallback, owner = entry["parameters"]
    same("sole list loan", [owner], entry["loans"])
    reads = [(b, s) for b in entry["blocks"] for s in b["steps"] if s[0] == "eval" and s[3][0] == "field"]
    [(block, field)] = reads
    same("cons head", [["field", 0, 2], [owner], None], field[3:])
    same("uniform acquired result", [[field[1], False]], entry["projections"])
    same("returned list element", ["return", field[1]], block["exit"])
    check(any(b["exit"] == ["return", fallback] for b in entry["blocks"]), "missing empty-list fallback")
    same("one compact slot load", [["i64", 0, 8]], operations(blocks, "load"))
    [(index, loaded)] = [(i, b) for i, b in enumerate(blocks) if operations([b], "load")]
    same("acquire the loaded word", {"params": ["i64"], "ops": [
        {"load": ["i64", 0, 8]}, {"call": ["fai_dup", [1]]}], "exit": {"return": [2]}}, loaded)
    same("head and fallback ownership", ["fai_drop", "fai_dup"], sorted(op[0] for op in operations(blocks, "call")))
    [guard] = [b for b in blocks if isinstance(b["exit"], dict) and "branch" in b["exit"]
               and any(dest == index for dest, _ in b["exit"]["branch"][1:])]
    same("nonempty list guard", [{"imm": ["and", 0, 1]}, {"const": ["i64", 0]}, {"imm": ["eq", 1, 0]}],
         guard["ops"])
    same("the boxed arm forwards the guarded list", [3, [index, [0]]], guard["exit"]["branch"][:2])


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
    elif label == "uniform-head":
        uniform_head(entry, blocks)
    elif label == "tag-and-header":
        guarded_drops(blocks)
    elif label == "borrowed-root":
        borrowed_root(entry, blocks)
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
    elif label == "inner-list-reuse":
        original, before = tail.reference(case["expected"])
        measured, after = tail.candidate(definition)
        same("nested list destinations", original, measured)
        same("Rust reuses the outer cell", [(("input", 0), 0)], tail.placements(original, before))
        same("Fai reuses the inner cell", [(("input", 0), 1)], tail.placements(measured, after))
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
                "inner-list-reuse": "linked cell reuse",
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
                elif "no-map-reuse" in result.get("controls", {}):
                    check(CASES[test] == "mapped-length", "unreviewed map control")
                    map_control(corpus[binary][test], result, result["controls"]["no-map-reuse"])
                    counts["mapped-length"] += 1
                elif "no-inline" in result.get("controls", {}):
                    mutual.control(corpus[binary][test], result, result["controls"]["no-inline"])
                    counts["reduced-lambda"] += 1
                else:
                    counts[verify(corpus[binary][test], result)] += 1
    return dict(counts)
