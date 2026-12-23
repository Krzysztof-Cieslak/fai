"""Exercise self-built closures inside the original Rust integration test bodies."""

from collections import defaultdict
from contextlib import ExitStack
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import bootstrap_cases as cases
import bootstrap_history as history
import bootstrap_intrinsics as intrinsics
from bootstrap_native import check
import bootstrap_observations as observations
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import bootstrap_space as space
import compiler


MARKER = b"FAI_RETAINED_IMAGE:"
SEED = "42"
MODES = {"default", "shadow-bounds", "no-fusion", "no-scalar-replacement", "no-reuse"}
ALLOCATIONS = {
    "allocation_controls::disabling_fusion_materializes_the_same_source_pipeline": "no-fusion",
    "allocation_controls::disabling_reuse_allocates_for_each_unique_list_rebuild": "no-reuse",
    "allocation_controls::shared_list_control_preserves_the_retained_snapshot": "no-reuse",
    "allocation_controls::disabling_scalar_replacement_restores_aggregate_storage": "no-scalar-replacement",
}

# A default image has two immutable records in the array input, or one
# permanent tuple in the untaken-arithmetic case. Keep the original failed
# allocation assertion and require the same test to pass with dynamic data.
STATIC = {
    "owned_maps::record_update_reuses_uniquely_owned_elements":
        ("Main.buildRecords", 2, 2, 0, "moving the slot keeps its record unique",
         "array elements can come from two permanent records"),
    "shared_int_boxes::an_untaken_branch_does_not_allocate_its_integer_box":
        ("Main.choose", 1, 0, 1, "only the selected tuple is constructed",
         "the constant alternative needs no dynamic integer or tuple"),
}


def executable(root, profile):
    args = ["cargo", "test", "--no-run", "--locked", "--profile", profile, "-p", "fai-tests",
            "--test", "retained_images", "--features", "bootstrap-images", "--message-format=json-render-diagnostics"]
    data = subprocess.check_output(args, cwd=root, timeout=3600, env={**os.environ, "FAI_BUILD_PROFILE": profile})
    [binary] = [Path(row["executable"]) for row in map(json.loads, data.splitlines())
                if row.get("executable") and row["target"]["name"] == "retained_images"]
    return rebuild.regular(binary)


def selected(binary):
    output = subprocess.check_output([binary, "--list", "--format=terse"], text=True, timeout=60)
    names = [line.removesuffix(": test") for line in output.splitlines() if line.endswith(": test")]
    check(names and len(names) == len(set(names)), "missing or repeated retained-image test")
    return image_tests(names)


def image_tests(names):
    # The integration modules also have Rust-only tests of object queries,
    # bundles, native linking, subprocess faults and a modified std module.
    # Do not count those as ordinary user programs run through the image ABI.
    other = {
        "array_repeat::full_width_repeat_count_checks_the_allocation_limit",
        "array_repeat::repeat_overflow_worker",
        "borrowed_result_inputs::the_array_controls_lend_one_parameter_and_consume_the_other",
        "borrowed_result_inputs::a_worker_forces_the_owned_argument_before_the_borrowed_one",
        "borrowed_result_inputs::native_calls_release_temporaries_after_returning_all_components",
        "bytes::worker_transport_retains_byte_reader_borrowing",
        "bytes::native_shared_readers_match_jit_results",
        "bytes::native_growth_across_the_mapping_boundary_preserves_values",
        "bytes::a_borrow_preserving_callee_edit_cuts_off_at_the_caller",
        "bytes_search::binary_search_survives_worker_serialization",
        "bytes_search::binary_search_links_and_runs_in_aot",
        "concurrent_arrays::scheduled_set_keeps_the_bounds_trap_even_with_spare_capacity",
        "concurrent_arrays::worker_generic_reads_preserve_aliases_and_float_bits",
        "concurrent_arrays::native_generic_reads_preserve_aliases_and_float_bits",
        "concurrent_literals::serialized_program_preserves_literal_fields_across_tasks",
        "concurrent_literals::native_literal_children_relocate_and_remain_immutable",
        "constants::native_initializers_link_across_files",
        "constants::worker_initializers_preserve_raw_and_uniform_results",
        "data_searches::resource_free_search_metadata_survives_worker_transport",
        "direct_result_returns::result_abi_preserves_the_cross_module_body_edit_firewall",
        "interface_choices::native_receiver_and_argument_order_is_identical",
        "interface_choices::receiver_trap_prevents_argument_evaluation",
        "interface_choices::argument_trap_prevents_method_evaluation",
        "interface_choices::trap_worker",
        "list_sort::standard_list_contracts_hold",
        "native_result_returns::text_pair_ranges_transfer_the_table_out_of_the_native_entry",
        "native_result_returns::native_result_components_survive_worker_serialization",
        "native_result_returns::native_result_components_link_and_run_in_aot",
        "ordered_arrays::native_fold_preserves_operand_order",
        "ordered_arrays::minimum_count_skips_reserved_builder_callbacks",
        "ordered_arrays::native_same_type_map_preserves_raw_float_results",
        "ordered_arrays::empty_repeat_still_evaluates_the_repeated_value_once",
        "ordered_arrays::contract_harness_emits_single_operation_loops",
        "ordered_arrays::complete_builder_retains_its_result_length_fact",
        "ordered_arrays::filtering_builder_does_not_claim_the_input_length",
        "owned_returns::run_bundle_preserves_owned_slots_and_recursive_returns",
        "owned_returns::native_scheduler_transfers_owned_aggregate_results",
        "owned_returns::a_record_body_edit_does_not_invalidate_an_unchanged_caller",
        "scalar_list_scans::scalar_list_shape_survives_the_worker_wire",
        "sroa::scalar_only_factory_keeps_its_previous_return_budget",
        "sroa::contracts_over_aggregate_function_pass",
        "static_partials::worker_round_trip_preserves_static_prefixes_across_tasks",
        "static_partials::a_native_partial_relocates_the_target_and_the_stored_values",
        "string_append::decimal_append_round_trips_through_the_worker_bundle",
        "string_append::native_decimal_append_preserves_a_prefix_shared_across_tasks",
        "string_literal_eq::worker_roundtrip_preserves_shared_literal_comparisons",
        "string_literal_eq::native_comparisons_read_both_ends_of_shared_text",
        "text_parsing::worker_boundaries_preserve_text_primitives",
        "text_parsing::native_boundaries_preserve_text_primitives",
        "union_returns::the_worker_preserves_repeated_fields_and_first_class_wrappers",
        "union_returns::native_union_payloads_keep_scalar_slots_and_ownership",
        "union_returns::updating_a_body_without_changing_the_union_keeps_caller_code_cached",
        "union_returns::layouts::a_nested_tag_and_its_projection_retain_the_constructor_shape",
        "union_returns::layouts::a_nested_list_keeps_its_cons_layout_across_a_split_result",
        "union_returns::layouts::serialized_results_keep_each_arms_header_and_scalar_bitmap",
        "union_returns::layouts::native_results_keep_each_arms_header_and_scalar_bitmap",
    }
    for module in ("borrowed_result_inputs", "bytes", "constants", "interface_choices", "interface_instances",
                   "merge_reuse", "ordered_arrays", "owned_returns", "union_returns"):
        other.update(f"{module}::{test}" for test in history.EXTRA[module])
    check(other <= set(names), f"missing independent tests: {sorted(other - set(names))}")
    # Select only the in-process tests from targets dominated by object,
    # worker and linker assertions. The checked-in inventory fixes each name.
    direct = {
        "compact_data": {
            "mixed_float_headers_and_updates_run_in_jit",
            "repeated_effectful_prefix_counts_keep_both_evaluations",
            "constructor_tag_outside_compact_range_uses_extended_layout",
            "generic_array_push_does_not_treat_a_data_field_as_a_descriptor",
        },
        "data_projections": {"owned_projected_children_outlive_their_parent",
                             "proptests::generic_children_match_the_rust_contents"},
        "local_constructors": {"proptests::constructor_branches_keep_integer_and_float_bits"},
        "match_fallthrough": {
            "the_scrutinee_runs_once_and_rejected_bodies_remain_lazy",
            "proptests::alternative_field_order_is_independent_of_binding_order",
            "proptests::overlapping_patterns_observe_source_order_and_preserve_full_width_fields",
        },
        "temporary_decimal": {"two_sequential_readers_allocate_no_temporary_strings"},
        "text_slicing": {"shared_slices_and_owned_callbacks_agree_in_jit"},
    }
    selected = {name for name in names if name.partition("::")[0] not in direct} - other
    for module, tests in direct.items():
        wanted = {f"{module}::{test}" for test in tests}
        check(wanted <= set(names), f"missing in-process tests: {sorted(wanted - set(names))}")
        selected.update(wanted)
    return sorted(selected)


def invoke(binary, test, log, images=None, *, dynamic=False):
    """Use one new process for each Rust assertion on each implementation."""
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("FAI_BOOTSTRAP_", "FAI_RETAINED_", "PROPTEST_"))}
    env.update(PROPTEST_RNG_SEED=SEED, PROPTEST_DISABLE_FAILURE_PERSISTENCE="1", RUST_BACKTRACE="0")
    if images is not None:
        env["FAI_RETAINED_IMAGES"] = str(images.resolve(strict=True))
    if dynamic:
        check(images is not None and test in STATIC, "unexpected retained image control")
        env["FAI_RETAINED_CONTROL"] = "no-static"
    command = [binary, "--exact", test, "--test-threads=1", "--show-output"]
    result = subprocess.run(command, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, timeout=180)
    log.write_bytes(result.stdout)
    difference = images is not None and not dynamic and test in STATIC
    check(result.returncode == (101 if difference else 0), f"{test}: unexpected assertion outcome; see {log}")
    return receipts(test, result.stdout, difference=difference)


def receipts(name, raw, *, difference=False):
    outcomes = re.findall(rb"^test (\S+) \.\.\. (ok|FAILED|ignored)$", raw, re.M)
    if difference:
        check(name in STATIC, "unreviewed retained image failure")
        _, _, observed, required, reason, _ = STATIC[name]
        assertion = f"assertion `left == right` failed: {reason}\n  left: {observed}\n right: {required}\n"
        check(outcomes == [(name.encode(), b"FAILED")] and raw.count(assertion.encode()) == 1
              and raw.count(b"panicked at ") == 1
              and raw.count(b"test result: FAILED. 0 passed; 1 failed; 0 ignored;") == 1,
              f"{name}: unexpected allocation assertion failure")
    else:
        check(outcomes == [(name.encode(), b"ok")]
              and raw.count(b"test result: ok. 1 passed; 0 failed; 0 ignored;") == 1,
              f"{name}: missing original assertion result")
    rows = [json.loads(line.removeprefix(MARKER)) for line in raw.splitlines() if line.startswith(MARKER)]
    check(rows and all(row["test"] == name for row in rows), f"{name}: missing test invocation")
    for row in rows:
        if "exit" in row:
            check("lookups" not in row and type(row["exit"]) is int and row["exit"] == 0,
                  f"{name}: invalid entry invocation")
        else:
            check(row["lookups"] and all(type(n) is int and n > 0 for n in row["lookups"].values()),
                  f"{name}: missing exported closure lookup")
    return rows


def inventory(rows, standard, *, dynamic=False):
    """A Rust path is a label. Only the SDK may supply standard-library bytes."""
    requests, targets = {}, defaultdict(set)
    for name, records in rows.items():
        for row in records:
            check(row["image"] is None, "reference test consumed a replay image")
            data = row["input"]
            source = data["files"]
            modes = {"no-static"} if dynamic else MODES
            check(data["mode"] in modes and data["focus"] in source and source
                  and all(isinstance(text, str) for text in source.values()), "invalid program input")
            same("standard-library sources", standard, data["standard"])
            module = re.search(r"(?m)^\s*module\s+([A-Za-z_][\w']*)", source[data["focus"]])
            check(module and module[1] == row["scope"], f"{name}: wrong entry module")
            key = rebuild.digest(data)
            requests[key] = data
            targets[key].update(row["scope"] + "." + item for item in row.get("lookups", ["main"]))
    return requests, targets


def controls(original):
    result = {}
    for name in sorted(STATIC.keys() & original.keys()):
        [record] = original[name]
        check(record["input"]["mode"] == "default", "cannot replace another allocation control")
        result[name] = [{**record, "input": {**record["input"], "mode": "no-static"}}]
    return result


def programs(original, standard):
    requests, exports = inventory(original, standard)
    dynamic = controls(original)
    inputs, targets = inventory(dynamic, standard, dynamic=True)
    check(requests.keys().isdisjoint(inputs), "control and ordinary image keys collided")
    return {**requests, **inputs}, {**exports, **targets}, dynamic


def prepare(session, data, names, image):
    case = {"files": list(data["files"].items()), "focus": data["focus"], "library": "sdk"}
    paths = cases.write_inputs(session.folder, case)
    process = session.process(data["mode"])
    response = cases.request(process, "inspect-image", paths)
    check(response["ok"] and not response["diagnostics"],
          f"{sorted(names)[:2]}: failed to compile test program: {response['diagnostics'][:3]}")
    request = response["image"]
    order = response["units"]
    check(order == sorted(set(order)) and "$launcher" in order and set(names) <= set(order),
          f"missing retained exports: {set(names) - set(order)}")
    units = dict(zip(order, request["units"], strict=True))
    proofs = {}
    for name in sorted(names):
        inspected = cases.request(process, "inspect", [name, *paths])
        check(inspected["ok"] and inspected["revision"] == response["revision"],
              f"{name}: export changed before inspection")
        batch = deepcopy(inspected["batch"])
        check(batch["settings"]["pic"] is True, "missing native relocation mode")
        batch["settings"]["pic"] = False
        same("retained worker instructions", batch, units[name])
        proofs[name] = observations.verify_native(name, inspected, session.tools, session.oracle, session.folder)
    image.write_bytes(intrinsics.encode(request))
    return {"image": compiler.file_digest(image), "order": order, "exports": proofs}


def verify_image(record, names, path):
    check(compiler.file_digest(rebuild.regular(path)) == record["image"], "retained image bytes changed")
    body = json.loads(path.read_bytes())
    order = record["order"]
    check(body["version"] == 1 and body["libraries"] == body["arguments"] == []
          and body["entry"] == "program_entry_cell" and body["builder"] == "program_builder_cell"
          and order == sorted(set(order)) and "$launcher" in order, "invalid retained image")
    units = dict(zip(order, body["units"], strict=True))
    start = units["$launcher"]
    launchers = [item["name"] for item in start["data"] if item["export"] and not item["writable"]]
    same("retained launcher cells", sorted([body["entry"], body["builder"]]), sorted(launchers))
    scheduled = [sig["name"] for sig in start["imports"]
                 if sig["name"] in {"fai_run_main", "fai_run_main_concurrent"}]
    check(type(body["concurrent"]) is bool and
          scheduled == ["fai_run_main_concurrent" if body["concurrent"] else "fai_run_main"],
          "inconsistent retained worker scheduling")
    same("retained function inventory", sorted(names), sorted(record["exports"]))
    for name, proof in record["exports"].items():
        history.check_object(proof)
        check(history.digest(proof["typed"]), "missing retained type observation")
        unit = units[name]
        [closure] = [item for item in unit["data"] if item["name"] == space.symbol(name)]
        check(closure["export"] and not closure["writable"] and not unit["settings"]["pic"],
              "expected an immutable uniform entry")
        same("retained function digest", proof["worker"], hashlib.sha256(intrinsics.encode(unit)).hexdigest())
        same("retained loop inventory", [key for key in order if key.startswith(name + "$loop$")],
             sorted(proof["generated"]))
        for symbol, generated in proof["generated"].items():
            history.check_object(generated)
            same("retained loop digest", generated["worker"], hashlib.sha256(intrinsics.encode(units[symbol])).hexdigest())


def paired(reference, replay, images):
    same("retained test names", sorted(reference), sorted(replay))
    for name, expected in reference.items():
        actual = replay[name]
        same("retained program count", len(expected), len(actual))
        for left, right in zip(expected, actual, strict=True):
            image = images[rebuild.digest(left["input"])]["image"]
            same(f"{name}: applied closures", {**left, "image": image}, right)


def allocation_controls(rows):
    """Compare the enabled, disabled and restored image requests, in invocation order."""
    for name in sorted(ALLOCATIONS.keys() & rows.keys()):
        records = rows[name]
        check(len(records) == 3, f"{name}: incomplete allocation control")
        before, disabled, restored = records
        check(before["input"]["mode"] == "default" and before["lookups"] == {"run": 1},
              f"{name}: expected the ordinary run closure")
        same("restored allocation image", before, restored)
        check(before["image"] != disabled["image"], f"{name}: unchanged control image")
        expected = {**before["input"], "mode": ALLOCATIONS[name]}
        same("allocation control inputs", {**before, "input": expected, "image": disabled["image"]}, disabled)


def check_static(directory, images, original, dynamic):
    def literals(name, variant):
        [record] = variant[name]
        key = rebuild.digest(record["input"])
        proof = images[key]
        target = STATIC[name][0]
        image = json.loads(rebuild.regular(directory / f"{key}.json").read_bytes())
        unit = image["units"][proof["order"].index(target)]
        data = [value for value in unit["data"] if value["name"].startswith("lit_")]
        check(all(not v["export"] and not v["writable"] and not v["relocations"] and v["align"] == 8
                  and len(v["bytes"]) == 24 for v in data), "unexpected permanent record layout")
        return proof["exports"][target], data

    for name in dynamic:
        normal, saved = literals(name, original)
        control, other = literals(name, dynamic)
        same("controlled type", normal["typed"], control["typed"])
        check(normal["worker"] != control["worker"] and not other and len(saved) == STATIC[name][1],
              "missing controlled storage difference")
        # A compact pair with two uniform slots, tag zero and an immortal count.
        header = (1 << 63) | (2 << 59) | (1 << 38)
        words = sorted([int.from_bytes(bytes(v["bytes"][i:i + 8]), "little") for i in (0, 8, 16)] for v in saved)
        expected = [[21, 41], [61, 81]] if name.startswith("owned_maps::") else [[1, 1]]
        same("permanent pair header and fields", [[header, *fields] for fields in expected], words)


def verify(directory, standard, expected):
    index = json.loads(rebuild.regular(directory / "index.json").read_bytes())
    names = sorted(index["cases"])
    check(names and index["seed"] == SEED and history.digest(index["executable"]) and
          history.digest(index["compiler"]), "invalid retained test index")
    inventory_file = rebuild.regular(directory / "cases.txt")
    same("retained test selection", ["fai-tests::" + name for name in names], inventory_file.read_text().splitlines())
    same("retained test inventory", expected, compiler.file_digest(inventory_file))
    results = {}
    for provider in ("reference", "candidate", "no-static"):
        results[provider] = {}
        for i, name in enumerate(names):
            if provider == "no-static" and name not in STATIC:
                check(provider not in index["cases"][name], "unrequested retained image control")
                continue
            path = rebuild.regular(directory / provider / f"{i:04}.txt")
            same("original assertion log", index["cases"][name][provider], compiler.file_digest(path))
            results[provider][name] = receipts(name, path.read_bytes(),
                                               difference=provider == "candidate" and name in STATIC)
    requests, targets, dynamic = programs(results["reference"], standard)
    same("retained image selection", sorted(requests), sorted(index["images"]))
    for key, record in index["images"].items():
        verify_image(record, targets[key], directory / "images" / f"{key}.json")
    paired(results["reference"], results["candidate"], index["images"])
    paired(dynamic, results["no-static"], index["images"])
    allocation_controls(results["candidate"])
    check_static(directory / "images", index["images"], results["reference"], dynamic)
    properties = sum("proptest" in name or "prop_test" in name for name in names)
    return {"count": len(names), "passed": len(names) - len(dynamic), "differences": sorted(dynamic),
            "properties": properties, "programs": len(requests),
            "exports": sum(map(len, targets.values())), "inventory": expected,
            "index": rebuild.digest(index), "compiler": index["compiler"]}


def standard(metadata):
    return {"<std>/" + path.removeprefix("std/"): sha for path, sha in metadata["files"].items()
            if path.startswith("std/") and path.endswith(".fai")}


def run(root, tools, oracle, binary, directory, names):
    directory.mkdir()
    for part in ("reference", "images", "candidate", "no-static"):
        (directory / part).mkdir()
    selection = directory / "cases.txt"
    selection.write_text("".join(f"fai-tests::{name}\n" for name in names), encoding="utf-8")
    metadata = json.loads((tools.sdk / "manifest.json").read_bytes())
    source = standard(metadata)
    check(source, "missing embedded source inventory")
    index = {"seed": SEED, "executable": compiler.file_digest(binary),
             "compiler": compiler.file_digest(tools.candidate), "cases": {}, "images": {}}
    original = {}
    for i, name in enumerate(names):
        log = directory / "reference" / f"{i:04}.txt"
        original[name] = invoke(binary, name, log)
        index["cases"][name] = {"reference": compiler.file_digest(log)}
    requests, exports, dynamic = programs(original, source)
    print(f"Retained images: {len(names)} original tests on {len(requests)} source/control groups", flush=True)
    images = directory / "images"
    with tempfile.TemporaryDirectory(dir=directory) as tmp, ExitStack() as stack:
        session = cases.Session(stack, tools, oracle, Path(tmp))
        for key, data in requests.items():
            record = prepare(session, data, exports[key], images / f"{key}.json")
            verify_image(record, exports[key], images / f"{key}.json")
            index["images"][key] = record
    for i, name in enumerate(names):
        log = directory / "candidate" / f"{i:04}.txt"
        replay = invoke(binary, name, log, images)
        paired({name: original[name]}, {name: replay}, index["images"])
        index["cases"][name]["candidate"] = compiler.file_digest(log)
        if name in dynamic:
            log = directory / "no-static" / f"{i:04}.txt"
            replay = invoke(binary, name, log, images, dynamic=True)
            paired({name: dynamic[name]}, {name: replay}, index["images"])
            index["cases"][name]["no-static"] = compiler.file_digest(log)
    check(index["executable"] == compiler.file_digest(binary) and
          index["compiler"] == compiler.file_digest(tools.candidate), "changed retained-image tools")
    rebuild.write(directory / "index.json", index)
    expected = compiler.file_digest(root / "bootstrap/retained-cases.txt")
    return verify(directory, source, expected)
