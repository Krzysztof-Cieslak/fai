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
MODES = {"default", "shadow-bounds", "no-fusion", "no-spread", "no-reuse"}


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
        "concurrent_arrays::scheduled_set_keeps_the_bounds_trap_even_with_spare_capacity",
        "concurrent_arrays::worker_generic_reads_preserve_aliases_and_float_bits",
        "concurrent_arrays::native_generic_reads_preserve_aliases_and_float_bits",
        "concurrent_literals::serialized_program_preserves_literal_fields_across_tasks",
        "concurrent_literals::native_literal_children_relocate_and_remain_immutable",
        "data_searches::resource_free_search_metadata_survives_worker_transport",
        "direct_result_returns::result_abi_preserves_the_cross_module_body_edit_firewall",
        "list_sort::standard_list_contracts_hold",
        "native_result_returns::text_pair_ranges_transfer_the_table_out_of_the_native_entry",
        "native_result_returns::native_result_components_survive_worker_serialization",
        "native_result_returns::native_result_components_link_and_run_in_aot",
        "owned_returns::run_bundle_preserves_owned_slots_and_recursive_returns",
        "owned_returns::native_scheduler_transfers_owned_aggregate_results",
        "owned_returns::a_record_body_edit_does_not_invalidate_an_unchanged_caller",
        "scalar_list_scans::scalar_list_shape_survives_the_worker_wire",
        "sroa::scalar_only_factory_keeps_its_previous_return_budget",
        "sroa::contracts_over_aggregate_function_pass",
        "static_partials::worker_round_trip_preserves_static_prefixes_across_tasks",
        "static_partials::a_native_partial_relocates_the_target_and_the_stored_values",
        "union_returns::the_worker_preserves_repeated_fields_and_first_class_wrappers",
        "union_returns::native_union_payloads_keep_scalar_slots_and_ownership",
        "union_returns::updating_a_body_without_changing_the_union_keeps_caller_code_cached",
        "union_returns::layouts::a_nested_tag_and_its_projection_retain_the_constructor_shape",
        "union_returns::layouts::a_nested_list_keeps_its_cons_layout_across_a_split_result",
        "union_returns::layouts::serialized_results_keep_each_arms_header_and_scalar_bitmap",
        "union_returns::layouts::native_results_keep_each_arms_header_and_scalar_bitmap",
    }
    for module in ("borrowed_result_inputs", "bytes", "merge_reuse", "owned_returns", "union_returns"):
        other.update(f"{module}::{test}" for test in history.EXTRA[module])
    check(other <= set(names), f"missing independent tests: {sorted(other - set(names))}")
    return sorted(set(names) - other)


def invoke(binary, test, log, images=None):
    """Use one new process for each Rust assertion on each implementation."""
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("FAI_BOOTSTRAP_", "FAI_RETAINED_", "PROPTEST_"))}
    env.update(PROPTEST_RNG_SEED=SEED, PROPTEST_DISABLE_FAILURE_PERSISTENCE="1", RUST_BACKTRACE="0")
    if images is not None:
        env["FAI_RETAINED_IMAGES"] = str(images.resolve(strict=True))
    command = [binary, "--exact", test, "--test-threads=1", "--show-output"]
    result = subprocess.run(command, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, timeout=180)
    log.write_bytes(result.stdout)
    check(result.returncode == 0, f"{test}: retained image assertion failed; see {log}")
    return receipts(test, result.stdout)


def receipts(name, raw):
    outcomes = re.findall(rb"^test (\S+) \.\.\. (ok|FAILED|ignored)$", raw, re.M)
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


def inventory(rows, standard):
    """A Rust path is a label. Only the SDK may supply standard-library bytes."""
    requests, targets = {}, defaultdict(set)
    for name, records in rows.items():
        for row in records:
            check(row["image"] is None, "reference test consumed a replay image")
            data = row["input"]
            source = data["files"]
            check(data["mode"] in MODES and data["focus"] in source and source
                  and all(isinstance(text, str) for text in source.values()), "invalid program input")
            same("standard-library sources", standard, data["standard"])
            module = re.search(r"(?m)^\s*module\s+([A-Za-z_][\w']*)", source[data["focus"]])
            check(module and module[1] == row["scope"], f"{name}: wrong entry module")
            key = rebuild.digest(data)
            requests[key] = data
            targets[key].update(row["scope"] + "." + item for item in row.get("lookups", ["main"]))
    return requests, targets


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


def verify(directory, standard, expected):
    index = json.loads(rebuild.regular(directory / "index.json").read_bytes())
    names = sorted(index["cases"])
    check(names and index["seed"] == SEED and history.digest(index["executable"]) and
          history.digest(index["compiler"]), "invalid retained test index")
    inventory_file = rebuild.regular(directory / "cases.txt")
    same("retained test selection", ["fai-tests::" + name for name in names], inventory_file.read_text().splitlines())
    same("retained test inventory", expected, compiler.file_digest(inventory_file))
    results = {}
    for provider in ("reference", "candidate"):
        results[provider] = {}
        for i, name in enumerate(names):
            path = rebuild.regular(directory / provider / f"{i:04}.txt")
            same("original assertion log", index["cases"][name][provider], compiler.file_digest(path))
            results[provider][name] = receipts(name, path.read_bytes())
    requests, targets = inventory(results["reference"], standard)
    same("retained image selection", sorted(requests), sorted(index["images"]))
    for key, record in index["images"].items():
        verify_image(record, targets[key], directory / "images" / f"{key}.json")
    paired(results["reference"], results["candidate"], index["images"])
    properties = sum("proptest" in name or "prop_test" in name for name in names)
    return {"count": len(names), "properties": properties, "programs": len(requests),
            "exports": sum(map(len, targets.values())), "inventory": expected,
            "index": rebuild.digest(index), "compiler": index["compiler"]}


def standard(metadata):
    return {"<std>/" + path.removeprefix("std/"): sha for path, sha in metadata["files"].items()
            if path.startswith("std/") and path.endswith(".fai")}


def run(root, tools, oracle, binary, directory, names):
    directory.mkdir()
    for part in ("reference", "images", "candidate"):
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
    programs, exports = inventory(original, source)
    print(f"Retained images: {len(names)} original tests on {len(programs)} source groups", flush=True)
    images = directory / "images"
    with tempfile.TemporaryDirectory(dir=directory) as tmp, ExitStack() as stack:
        session = cases.Session(stack, tools, oracle, Path(tmp))
        for key, data in programs.items():
            record = prepare(session, data, exports[key], images / f"{key}.json")
            verify_image(record, exports[key], images / f"{key}.json")
            index["images"][key] = record
    for i, name in enumerate(names):
        log = directory / "candidate" / f"{i:04}.txt"
        replay = invoke(binary, name, log, images)
        paired({name: original[name]}, {name: replay}, index["images"])
        index["cases"][name]["candidate"] = compiler.file_digest(log)
    check(index["executable"] == compiler.file_digest(binary) and
          index["compiler"] == compiler.file_digest(tools.candidate), "changed retained-image tools")
    rebuild.write(directory / "index.json", index)
    expected = compiler.file_digest(root / "bootstrap/retained-cases.txt")
    return verify(directory, source, expected)
