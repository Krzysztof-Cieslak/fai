"""Exercise self-built closures inside the original Rust integration test bodies."""

from collections import defaultdict
from contextlib import ExitStack, contextmanager
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import bootstrap_cases as cases
from bootstrap_cache import DRIVER_IMAGES
import bootstrap_contract_images as contracts
import bootstrap_differences as differences
import bootstrap_history as history
import bootstrap_intrinsics as intrinsics
import bootstrap_memory as memory
from bootstrap_native import check
import bootstrap_observations as observations
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import bootstrap_space as space
import compiler


MARKER = b"FAI_RETAINED_IMAGE:"
SEED = "42"
LOOPBACK = {"http", "http_keep_alive", "http_redirect_bodies", "http_scoped", "net", "network_ports"}
CERTIFICATES = {
    "http::https_client_and_server_round_trip",
    "http::https_megabyte_request_and_response_round_trip",
    "http::https_megabyte_chunks_round_trip",
    "http_keep_alive::tls_server_reuses_one_session_for_multiple_requests",
    "http_scoped::pool_trusts_its_configured_extra_roots",
}
FAULTS = {
    "array_repeat::full_width_repeat_count_checks_the_allocation_limit": {"factory": 1},
    "bytes_faults::negative_byte_index_traps_in_jit": None,
    "bytes_faults::byte_length_is_not_a_valid_index": None,
    "bytes_faults::full_width_negative_byte_index_survives_worker_transport": None,
    "generated_loop_facts::worker_generated_bounds_do_not_validate_a_different_array": None,
    "interface_choices::receiver_trap_prevents_argument_evaluation": None,
    "interface_choices::argument_trap_prevents_method_evaluation": None,
}
WORKERS = {
    "closure_escape": ("closure_worker", 15),
    "float_layout": ("float_worker", 15),
    "fused_ranges": ("range_worker", 11),
    "fusion_safety": ("fusion_worker", 14),
    "array_repeat": ("repeat_overflow_worker", 1),
    "bytes_faults": ("byte_fault_worker", 3),
    "interface_choices": ("trap_worker", 2),
    "generated_loop_facts": ("invalid_generated_worker_child", 1),
}
WIRE_FAULTS = {
    "bytes_faults::full_width_negative_byte_index_survives_worker_transport",
    "generated_loop_facts::worker_generated_bounds_do_not_validate_a_different_array",
}
MEMBER = "mutual_reuse::a_serialized_member_preserves_the_borrow_its_caller_expects"
PACKAGES = "package_imports::worker_bundle_preserves_same_named_dependency_identities"
IMPORTS = {
    PACKAGES: "worker",
    "package_imports::jit_compiles_distinct_same_named_dependency_modules": "jit",
    "package_imports::aot_links_distinct_same_named_dependency_modules": "native",
}
SEARCH = "data_searches::resource_free_search_metadata_survives_worker_transport"
LEAVES = "bundle::reference_free_array_classes_survive_the_worker_boundary"
ARRAYS = {"Main.units", "Main.characters", "Main.floats", "Main.integers", "Main.bools", "Main.shared"}
CLASS_READERS = {
    "byte_spans::a_span_with_a_literal_wide_integer_tuple_uses_compiled_masks": "Bytes.fixedSpan",
    "byte_spans::a_string_with_four_literal_words_uses_compiled_masks": "Bytes.fixedText",
    "byte_spans::a_class_selected_by_a_parameter_uses_the_dynamic_span": "Bytes.varyingSpan",
    "byte_spans::a_single_unknown_class_word_keeps_dynamic_string_validation": "Bytes.varyingText",
}
MASKS = {
    MEMBER: {"MutualReuse.even": [True]},
    "bytes::worker_transport_retains_byte_reader_borrowing": {"Main.scan": [True, False, False]},
    "text_slicing::slice_borrowing_survives_worker_serialization": {"Cut.cut": [True, False, False]},
    "byte_spans::byte_span_borrowing_survives_worker_serialization": {
        "Bytes.testSpan": [True, False, False, True],
        "Bytes.testAll": [True, False, False, False, False],
    },
    "text_pair_encoding::encoding_preserves_per_argument_borrows_across_worker_serialization": {
        "String.testRenderPairs": [True] * 5,
        "String.testRenderRows": [True, True, True, True, False, False, True],
    },
}
INSPECTED = ARRAYS | {"Main.find"} | {name for group in MASKS.values() for name in group}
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


def allocation_sources(root):
    modules = {name.partition("::")[0] for name in STATIC}
    return {name: rebuild.regular(root / f"crates/fai-tests/tests/{name}.rs").read_text(encoding="utf-8")
            for name in sorted(modules)}


def allocation_site(name, raw, sources):
    """Identify the failed allocation assertion after the value and release checks."""
    module, function = name.split("::")
    path = f"crates/fai-tests/bootstrap/../tests/{module}.rs"
    pattern = rf"^thread '{re.escape(name)}'(?: \(\d+\))? panicked at {re.escape(path)}:(\d+):5:$"
    found = re.findall(pattern, raw.decode(), re.M)
    check(len(found) == 1, "missing allocation assertion location")
    line = int(found[0])
    text = sources[module].splitlines()
    check(0 < line <= len(text), "invalid allocation assertion line")
    _, _, _, required, reason, _ = STATIC[name]
    same("allocation predicate", f'    assert_eq!(allocations, {required}, "{reason}");', text[line - 1])
    header = next((s for s in reversed(text[:line - 1]) if s.startswith("fn ")), None)
    same("allocation assertion owner", f"fn {function}() {{", header)
    return {"path": path, "line": line, "column": 5, "predicate": text[line - 1].strip()}


def executables(root, profile):
    targets = ["retained_images", "integration_inventory"]
    args = ["cargo", "test", "--no-run", "--locked", "--profile", profile, "-p", "fai-tests",
            "--features", "bootstrap-images", "--message-format=json-render-diagnostics"]
    for target in targets:
        args.extend(["--test", target])
    data = subprocess.check_output(args, cwd=root, timeout=3600, env={**os.environ, "FAI_BUILD_PROFILE": profile})
    paths = [(row["target"]["name"], rebuild.regular(Path(row["executable"])))
             for row in map(json.loads, data.splitlines()) if row.get("executable")
             and row["target"]["name"] in targets and row["target"]["kind"] == ["test"]]
    same("integration inventory targets", sorted(targets), sorted(name for name, _ in paths))
    return dict(paths)


def selected(binary):
    return image_tests(cases.list_tests(binary, properties=True))


def qualified(names):
    """Keep driver-library assertions under their original crate, including in the aggregate binary."""
    return sorted(("fai-driver::" if n in DRIVER_IMAGES else "fai-tests::") + n for n in names)


def write_selection(path, names):
    """Render the reviewed list directly from libtest discovery."""
    check(names and names == sorted(set(names)), "invalid retained selection")
    path.write_text("".join(f"{name}\n" for name in qualified(names)), encoding="utf-8")


def image_tests(names):
    # Exclude independent queries, Rust-only wire fields, CLI invocations
    # and fault workers that cannot consume an ordinary image.
    other = {
        "algorithms::expr_eval_oracle_uses_no_deep_recursion",
        "algorithms::registry_is_fully_covered",
        "algorithms::ocaml_baseline_matches_oracle",
        "net::aot_built_tcp_echo_runs",
        "memory_measurements::memory_fixture_sources_have_canonical_layout",
        "hash_update::update_has_one_hash_and_one_probe_load_per_step",
        "hash_update::updater_requires_a_pure_arrow",
        "closure_escape::closure_worker",
        "float_layout::float_worker",
        "concurrency::aot_built_concurrent_program_runs",
        "concurrency::aot_concurrent_program_runs_on_a_single_worker",
        "http_headers::header_lookup_body_edits_keep_the_callers_cached_types",
        "http_headers::selective_reads_borrow_headers_and_bulk_enumeration_can_consume_them",
        "initializer_order::a_same_arity_body_edit_keeps_the_callers_native_object_cached",
        "permuted_operands::indexing_loop_borrows_its_invariant_owner",
        "primitive_forwarding::renaming_a_forwarding_parameter_preserves_the_callers_object",
        "array_repeat::repeat_overflow_worker",
        "bytes_faults::byte_fault_worker",
        "fused_ranges::range_worker",
        "fusion_safety::fusion_worker",
        "generated_loop_facts::invalid_generated_worker_child",
        "generated_loop_facts::generated_loop_fact_edits_match_clean_bundles",
        "generated_loop_facts::run_workers_receive_generated_entry_and_result_facts",
        "generated_loop_facts::contract_workers_receive_generated_entry_and_result_facts",
        "generated_loop_facts::comment_edits_keep_generated_fact_queries_unchanged",
        "locality::reporting_preserves_cached_ir_and_native_objects",
        "locality::worker_roundtrip_preserves_diagnostic_sites",
        "compression::compression_bridge_preserves_signature_firewalls",
        "regex::native_regex_types_preserve_the_cross_module_firewall",
        "bundle::builds_a_bundle_for_a_single_module",
        "bundle::cross_module_bundle_reconstructs_distinct_modules",
        "bundle::native_capability_sample_recipe_runs",
        "bundle::jit_run_bundle_calls_a_user_foreign_via_a_loaded_library",
        "bundle::no_main_reports_no_entry_point_and_no_bundle",
        "bundle::reachable_unsupported_construct_blocks_the_bundle",
        "text_pair_encoding::encoder_body_edits_preserve_caller_types_and_match_clean_compilation",
        "borrowed_result_inputs::the_array_controls_lend_one_parameter_and_consume_the_other",
        "bytes::a_borrow_preserving_callee_edit_cuts_off_at_the_caller",
        "direct_result_returns::result_abi_preserves_the_cross_module_body_edit_firewall",
        "interface_choices::trap_worker",
        "ordered_arrays::complete_builder_retains_its_result_length_fact",
        "ordered_arrays::filtering_builder_does_not_claim_the_input_length",
        "owned_returns::a_record_body_edit_does_not_invalidate_an_unchanged_caller",
        "sroa::scalar_only_factory_keeps_its_previous_return_budget",
        "union_returns::updating_a_body_without_changing_the_union_keeps_caller_code_cached",
        "union_returns::layouts::a_nested_tag_and_its_projection_retain_the_constructor_shape",
        "union_returns::layouts::a_nested_list_keeps_its_cons_layout_across_a_split_result",
    }
    for module in ("borrowed_buffer_scans", "borrowed_result_inputs", "bytes", "compact_data", "concat_folds",
                   "constants", "http_headers", "initializer_order", "interface_choices", "interface_instances", "match_fallthrough",
                   "locality", "merge_reuse", "mutual_reuse", "ordered_arrays", "owned_returns", "permuted_operands",
                   "primitive_forwarding", "union_returns"):
        other.update(f"{module}::{test}" for test in history.EXTRA[module])
    check(other <= set(names), f"missing independent tests: {sorted(other - set(names))}")
    # Select just the executable cases in mixed targets. The checked-in
    # inventory fixes each name and the receipts distinguish each transport.
    direct = {
        "build_tests": {name.partition("::")[2] for name in DRIVER_IMAGES},
        "package_imports": {name.partition("::")[2] for name in IMPORTS},
        "named_suites": {"embedded_testing_helpers_satisfy_their_contracts"},
        "sort_patterns": {
            "compiled_no_sort_negative_control_disagrees_with_oracle",
            "ascending_matches_peers", "descending_matches_peers", "shuffled_matches_peers",
            "equal_matches_peers", "few_keys_match_peers", "partial_runs_match_peers",
            "empty_input_matches_peers", "singleton_matches_peers",
        },
        "tree_lookup": {
            "empty_shapes_and_misses_match", "singleton_shapes_and_hits_match", "two_node_shapes_match",
            "odd_shapes_match", "benchmark_shapes_and_all_queries_match", "proptests::generated_small_shapes_match",
            "native_lookup_worker_keeps_its_tree_across_requests", "native_build_worker_rebuilds_for_each_request",
        },
        "contracts": contracts.INLINE,
        "perceus_storage": {
            "fixed_concurrency_keeps_mapping_retention_bounded",
            "a_transferred_cell_retains_its_slab_until_the_receiver_releases_it",
            "a_transferred_large_array_retains_only_its_mapping",
            "retained_system_sized_headers_use_bounded_storage",
            "retained_mapped_headers_release_all_mappings",
        },
        "http_framing": {
            "large_body_collection_has_linear_allocation_volume",
            "chunk_line_compaction_preserves_trailing_bytes_and_rebases_the_cursor",
            "request_body_survives_after_the_next_request_is_parsed",
            "cursor_compaction_preserves_a_split_terminator_and_following_request",
            "truncated_trailers_never_invoke_connection_release",
            "completion_receives_buffered_bytes_after_trailers",
            "large_chunks_are_yielded_in_bounded_pieces",
            "buffered_request_reads_bound_the_batch_and_final_remainder",
            "chunked_request_keeps_original_input_and_cursor_behind_trailers",
            "materialized_body_and_duplicate_headers_survive_the_next_request",
            "body_collection_keeps_shared_chunks_immutable",
            "header_search_preserves_single_byte_fragments",
            "resumed_header_search_keeps_the_first_terminator_and_surplus",
            "framing_line_search_preserves_split_crlf",
            "framing_line_limit_is_relative_to_the_chunk_cursor",
            "a_lazy_chunk_pull_does_not_validate_the_next_terminator_early",
            "cursor_header_limit_excludes_the_consumed_prefix",
            "cursor_counts_only_the_unread_bytes_of_an_incomplete_head",
            "full_width_content_length_with_a_nonzero_cursor_waits_for_more_data",
            "a_close_decision_and_a_surplus_cursor_can_coexist",
            "header_scanners_honor_view_offsets_and_empty_suffixes",
            "decimal_header_from_a_view_rejects_trailing_unicode",
            "unframed_post_preserves_pipelined_surplus_without_an_extra_read",
            "byte_head_parser_handles_many_fields_in_constant_stack",
            "protocol_collection_keeps_trimmed_values_and_original_fields",
            "body_collection_does_not_return_a_partial_body_after_an_error",
            "body_collection_rejoins_split_utf8_before_decoding",
            "enormous_advertised_request_lengths_do_not_enlarge_the_read_batch",
        },
        "http_serialization": {
            "buffered_binary_chunks_are_joined_once_in_wire_order",
            "an_empty_chunk_list_has_zero_length", "a_single_chunk_counts_utf8_bytes",
            "multi_chunk_measurement_includes_empty_and_binary_chunks",
            "deferred_and_materialized_chunks_produce_identical_bytes",
            "a_late_body_failure_prevents_a_buffered_head_write", "body_size_overflow_is_checked_before_arithmetic",
            "sized_head_field_rendering_keeps_constant_stack",
            "scoped_large_head_preserves_the_input_alias_and_constant_stack",
            "prepared_size_counts_the_entire_wire_message_at_the_admission_limit",
            "one_more_wire_byte_exceeds_the_admission_limit",
            "prepared_chunked_body_stays_lazy_until_after_its_head_is_sent",
            "prepared_buffered_body_fails_before_exposing_any_bytes",
        },
        "byte_spans": {*(name.partition("::")[2] for name in CLASS_READERS),
                       "byte_spans_preserve_shared_buffers_classes_and_uniform_indices_in_jit",
                       "byte_span_borrowing_survives_worker_serialization",
                       "native_byte_spans_preserve_owned_callback_boundaries"},
        "compact_construction": {"worker_roundtrip_preserves_effect_order_and_value_representations",
                                 "native_construction_survives_suspension_and_task_transfer"},
        "consume_fields": {"worker_roundtrip_preserves_shared_values_and_generic_fields",
                           "native_concurrent_transfers_preserve_shared_values_and_generic_fields"},
        "data_projections": {"owned_projected_children_outlive_their_parent",
                             "proptests::generic_children_match_the_rust_contents"},
        "result_callbacks": {"a_serialized_worker_reuses_the_frame_and_keeps_prior_callbacks",
                             "native_loops_run_one_hundred_thousand_steps_with_two_workers"},
        "string_indices": {"native_string_indices_leave_no_live_boxes",
                           "worker_string_indices_leave_no_live_boxes"},
        "temporary_decimal": {"two_sequential_readers_allocate_no_temporary_strings",
                              "worker_bundle_preserves_repeated_reads_and_an_escaping_substring",
                              "two_native_workers_preserve_repeated_reads_and_an_escaping_substring"},
        "text_slicing": {"shared_slices_and_owned_callbacks_agree_in_jit",
                          "shared_slices_and_owned_callbacks_agree_in_aot",
                          "slice_borrowing_survives_worker_serialization",
                          "uniform_slice_indices_retain_their_owners_after_the_call"},
    }
    selected = {name for name in names if name.partition("::")[0] not in direct} - other
    for module, tests in direct.items():
        wanted = {f"{module}::{test}" for test in tests}
        check(wanted <= set(names), f"missing in-process tests: {sorted(wanted - set(names))}")
        selected.update(wanted)
    check(contracts.TESTS <= selected and CERTIFICATES <= selected, "missing contract or TLS assertions")
    return sorted(selected)


def loopback(command, images, env):
    """Both compilations get the same local ports, isolated from the host and other tests."""
    args = ["/usr/bin/bwrap", "--unshare-all", "--unshare-user", "--disable-userns",
            "--die-with-parent", "--new-session", "--cap-drop", "ALL",
            "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--chdir", "/tmp",
            "--ro-bind", "/usr", "/usr", "--symlink", "usr/lib", "/lib",
             "--symlink", "usr/lib64", "/lib64", "--symlink", "usr/bin", "/bin",
             "--ro-bind", command[0], "/tests/suite"]
    # Debian's /usr/bin/cc resolves through /etc/alternatives.
    if Path("/etc/alternatives").is_dir():
        args.extend(["--ro-bind", "/etc/alternatives", "/etc/alternatives"])
    env.update(HOME="/tmp", PATH="/usr/bin:/bin", FAI_RETAINED_PRIVATE_LOOPBACK="1")
    if images is not None:
        args.extend(["--ro-bind", images, "/images"])
        env["FAI_RETAINED_IMAGES"] = "/images"
    return [*args, "--", "/tests/suite", *command[1:]]


def loopback_pair(records):
    """Reuse both strings generated by rcgen inside the original disposable loopback test."""
    [record] = records
    data = record["input"]
    text = data["files"][data["focus"]].replace("\\n", "\n")
    def extract(label):
        matches = set(re.findall(rf"-----BEGIN {label}-----\n[A-Za-z0-9+/=\n]+-----END {label}-----\n", text))
        check(len(matches) == 1, "ambiguous or missing loopback test data")
        return matches.pop()
    return json.dumps([extract("CERTIFICATE"), extract("PRIVATE KEY")])


def invoke(binary, test, log, images=None, *, dynamic=False, original=None):
    """Use one new process for each Rust assertion on each implementation."""
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("FAI_BOOTSTRAP_", "FAI_RETAINED_", "PROPTEST_"))}
    env.update(PROPTEST_RNG_SEED=SEED, PROPTEST_DISABLE_FAILURE_PERSISTENCE="1", RUST_BACKTRACE="0",
               FAI_RETAINED_TEST=test)
    if images is not None:
        env["FAI_RETAINED_IMAGES"] = str(images.resolve(strict=True))
        if test in CERTIFICATES:
            env["FAI_RETAINED_LOOPBACK_PAIR"] = loopback_pair(original)
    if dynamic:
        check(images is not None and test in STATIC, "unexpected retained image control")
        env["FAI_RETAINED_CONTROL"] = "no-static"
    command = [binary, "--exact", test, "--test-threads=1", "--show-output"]
    if test.partition("::")[0] in LOOPBACK:
        command = loopback(command, images, env)
    with ExitStack() as stack:
        cwd = None
        if test.startswith(("build_tests::", "bundle::", "memory_measurements::", "package_imports::")):
            env["TMPDIR"] = stack.enter_context(tempfile.TemporaryDirectory(dir=log.parent))
        if test in {"concurrency::tasks_do_file_io_concurrently",
                    "handle_identity::file_readers_and_writers_keep_their_identity"} or test.startswith("filesystem::"):
            cwd = stack.enter_context(tempfile.TemporaryDirectory(dir=log.parent))
        # A peer can print an expected failure while libtest is between its
        # test name and outcome. Keep that diagnostic out of the outcome line.
        result = subprocess.run(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=3600 if test in contracts.TESTS else 240)
    if result.stderr:
        log.with_suffix(".stderr").write_bytes(result.stderr)
    log.write_bytes(result.stdout)
    difference = images is not None and not dynamic and test in STATIC
    check(result.returncode == (101 if difference else 0), f"{test}: unexpected assertion outcome; see {log}")
    return receipts(test, result.stdout, difference=difference)


def residency(name, raw):
    """Keep current and peak RSS separate from runtime allocation counts."""
    prefix = b"FAI_RETAINED_RSS:"
    data = [json.loads(line.removeprefix(prefix)) for line in raw.splitlines() if line.startswith(prefix)]
    if not name.startswith("memory_measurements::") or name.partition("::")[2] in {
            "invalid_preparation_is_rejected_before_measurement", "extra_requests_after_the_result_are_rejected",
            "out_of_range_arguments_never_become_observations"}:
        check(not data, "unexpected RSS observations")
        return None
    check(len(data) == 1 and len(data[0]) == 4 and all(type(x) is int and x > 0 for x in data[0])
          and data[0][3] >= data[0][0], "missing or invalid worker residency")
    return data[0]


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
    if name.startswith(("memory_measurements::", "aot_benchmarks::")):
        check(len(rows) == 1 and rows[0]["input"].get("transport") == "native", "expected native workload")
        residency(name, raw)
    executable = contracts.selection_rows(name, rows)
    if not executable:
        return rows
    if name in FAULTS or name.startswith("fusion_safety::"):
        wire = name in WIRE_FAULTS
        check(len(rows) == 1 and rows[0].get("fault") is True and "exit" not in rows[0]
              and "built" not in rows[0] and "entries" not in rows[0]
              and rows[0]["input"].get("transport") == ("worker" if wire else None),
              "missing or unexpected fault worker invocation")
        same("applied fault worker", FAULTS.get(name), rows[0].get("lookups"))
        return rows
    if name.startswith("perceus_storage::retained_"):
        same("short and long retained-header calls", [{"headerStorage": 1}] * 2,
             [row["lookups"] for row in rows])
        same("retained-header source", rows[0]["input"], rows[1]["input"])
    elif name.startswith("perceus_storage::"):
        same("compiled array factory", [("Transfer", {"create": 1})],
             [(row["scope"], row["lookups"]) for row in rows])
    for row in executable:
        check("fault" not in row, "unexpected worker fault")
        transport = row["input"].get("transport", "jit")
        if name in DRIVER_IMAGES or name in IMPORTS:
            expected = DRIVER_IMAGES.get(name, IMPORTS.get(name))
            check(len(rows) == 1 and transport == expected, "wrong driver or package execution path")
            if transport == "jit":
                function = {"build_tests::jit_compile_applies_a_named_function": "double",
                            "build_tests::colliding_source_names_stay_distinct_in_jit": "run"}.get(name, "compute")
                same("requested public closure", {function: 1}, row.get("lookups"))
        if name in CLASS_READERS:
            check(len(rows) == 1 and transport == "object" and row.get("concurrent") is True
                  and row.get("object") == CLASS_READERS[name] and not {"built", "exit", "lookups", "entries"} & row.keys(),
                  "missing or wrong embedded object reader")
            continue
        check(transport in {"jit", "native", "worker"} and "object" not in row, "unexpected test transport")
        if name in MASKS or name == SEARCH or name.startswith("bundle::"):
            check(len(rows) == 1 and transport == "worker" and "built" not in row,
                  "expected one serialized worker")
        if name in MASKS:
            entries = [{"id": dict(zip(("module", "name"), key.split("."), strict=True)),
                        "entry_borrowed": mask} for key, mask in MASKS[name].items()]
            same("worker borrow signatures", entries, row.get("entries"))
            check(all(type(v) is bool for e in row["entries"] for v in e["entry_borrowed"]),
                  "non-Boolean worker loan")
        else:
            check("entries" not in row, "unrequested worker entries")
        if name == PACKAGES:
            same("distinct dependency modules", [2, 2], row.get("dependencyModules"))
        else:
            check("dependencyModules" not in row, "unexpected dependency module observation")
        if name in {MEMBER, PACKAGES}:
            check("exit" not in row and "lookups" not in row, "inspection-only worker reported execution")
            continue
        if transport == "native":
            check(row.get("built") is True and "exit" not in row and "lookups" not in row,
                  f"{name}: unsuccessful native build")
        elif "exit" in row:
            check("lookups" not in row and type(row["exit"]) is int and row["exit"] == 0,
                  f"{name}: invalid entry invocation")
        else:
            check(transport == "jit" and row["lookups"] and all(type(n) is int and n > 0 for n in row["lookups"].values()),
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
            check(data["mode"] in modes and all(isinstance(text, str) for text in source.values()),
                  "invalid program input")
            same("standard-library sources", standard, data["standard"])
            if data.get("transport") == "contracts":
                check(name in contracts.TESTS or contracts.algorithm(name), "unexpected contract invocation")
                key = rebuild.digest(data)
                requests[key] = data
                targets[key].update(contracts.entries(name, row))
                continue
            if "transport" in data:
                check(data["transport"] in {"native", "worker", "object"} and data["mode"] == "default",
                      "unexpected transported program")
                if data["transport"] == "object":
                    check(name in CLASS_READERS and "extension" in data, "unexpected embedded object")
            scope = row["scope"]
            if "extension" in data:
                _, module, _ = memory.extension(data, name)
                if not source:
                    same("embedded entry module", module, scope)
                    scope = memory.physical(scope)
            if source or "extension" not in data:
                check(data["focus"] in source, "invalid program input")
                declared = re.search(r"(?m)^\s*module\s+([A-Za-z_][\w']*)", source[data["focus"]])
                check(declared and declared[1] == scope, f"{name}: wrong entry module")
            if name in IMPORTS:
                fields = {"files", "focus", "mode", "standard", "owners"}
                if IMPORTS[name] != "jit":
                    fields.add("transport")
                check(data.keys() == fields and scope == "App", "unexpected dependency image")
                scope = memory.dependency_scope(data)
            elif "owners" in data or name.startswith("sqlite::"):
                check(name.startswith("sqlite::") and set(data) == {"files", "focus", "mode", "standard", "owners"}
                      and scope == "SqliteTest", "unexpected scoped package test")
                scope = memory.package_scope(data, scope)
            key = rebuild.digest(data)
            requests[key] = data
            if name in CLASS_READERS:
                targets[key].add(CLASS_READERS[name])
                continue
            targets[key].update(scope + "." + item for item in row.get("lookups", ["main"]))
            targets[key].update(MASKS.get(name, {}))
            if name == SEARCH:
                targets[key].add("Main.find")
            if name == LEAVES:
                targets[key].update(ARRAYS)
            if name == PACKAGES:
                targets[key].update(memory.dependency_values())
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


def validate_extensions(requests):
    keys = {memory.extension(data)[0] for data in requests.values() if "extension" in data}
    same("all reviewed library fixtures exercised", sorted(memory.approved()), sorted(keys))


def separate_driver(data):
    return "extension" in data or "owners" in data or data.get("transport") in {"native", "contracts"}


def check_worker_entry(name, unit, proof, expected, *, tree=False):
    """Check ownership against the actual worker entry, including its parameter convention."""
    definition = proof["definition"]
    same("serialized ownership", proof["owned"], rebuild.digest(definition))
    same("worker definition", name, ".".join(definition["id"]))
    entry = definition["entry"]
    shape = entry["signature"]
    same("inspected worker loans", expected, shape["borrowed"])
    check(all(type(v) is bool for v in shape["borrowed"]) and shape["reuse"] is None,
          "unsupported worker entry shape")
    observations.verify_signature(name, shape, unit)
    [direct] = [f for f in unit["functions"] if f["export"]]
    args = ""
    for arg, loan in zip(shape["arguments"], expected, strict=True):
        check(arg == "word" or (arg == "int" and not loan), "unexpected worker slot")
        args += "b" if loan else "v" if arg == "word" else "i"
    prefix = space.symbol(name).removesuffix("closure")
    check(direct["signature"]["name"].startswith(prefix + args + "_"), "worker ABI lost a loan")
    if tree:
        same("tree search ABI", prefix + "ib_n", direct["signature"]["name"])
        differences.borrowed_root(entry, direct["blocks"])


def worker_entries(requests, targets, images, directory, original):
    """Bind each inspected loan to its serialized definition and to its libtest receipt."""
    for test in (MASKS.keys() | {SEARCH}) & original.keys():
        [row] = original[test]
        key = rebuild.digest(row["input"])
        check(requests[key]["transport"] == "worker", "worker entry was not serialized")
        image = images[key]
        body = json.loads(rebuild.regular(directory / f"{key}.json").read_bytes())
        units = dict(zip(image["order"], body["units"], strict=True))
        expected = {"Main.find": [False, True]} if test == SEARCH else MASKS[test]
        for name, mask in expected.items():
            check(name in targets[key], "worker proof is missing its original subject")
            check_worker_entry(name, units[name], image["exports"][name], mask, tree=test == SEARCH)
    if MEMBER in original:
        sibling = "mutual_reuse::worker_member_preserves_the_callers_borrowed_list"
        same("executed mutual wrapper", original[MEMBER][0]["input"], original[sibling][0]["input"])
    if PACKAGES in original:
        [row] = original[PACKAGES]
        key = rebuild.digest(row["input"])
        for name, mode in IMPORTS.items():
            [record] = original[name]
            expected = {k: v for k, v in row["input"].items() if k != "transport"}
            if mode != "jit":
                expected["transport"] = mode
            same("same-named dependencies across execution paths", expected, record["input"])
        check(memory.dependency_values() <= targets[key], "missing dependency value exports")
    if LEAVES in original:
        [row] = original[LEAVES]
        key = rebuild.digest(row["input"])
        image = images[key]
        body = json.loads(rebuild.regular(directory / f"{key}.json").read_bytes())
        units = dict(zip(image["order"], body["units"], strict=True))
        for name in ARRAYS:
            memory.array_release(name, units[name], image["exports"][name])


def prepare(session, data, names, image, *, driver=None):
    if data.get("transport") == "contracts":
        return contracts.prepare(driver, session.tools, data, names, image, session.folder)
    case = {"files": list(data["files"].items()), "focus": data["focus"], "library": "sdk"}
    paths = cases.write_inputs(session.folder, case) if data["files"] and "owners" not in data else []
    if separate_driver(data):
        response, views = memory.invoke(driver, session.tools, data, names, paths, session.folder)
    else:
        process = session.process(data["mode"])
        response = cases.request(process, "inspect-image", paths)
        views = {}
    check(response["ok"] and not response["diagnostics"],
          f"{sorted(names)[:2]}: failed to compile test program: {response['diagnostics'][:3]}")
    request = response["image"]
    order = response["units"]
    check(order == sorted(set(order)) and "$launcher" in order and set(names) <= set(order),
          f"missing retained exports: {set(names) - set(order)}")
    units = dict(zip(order, request["units"], strict=True))
    proofs = {}
    for name in sorted(names):
        inspected = views[name] if views else cases.request(process, "inspect", [name, *paths])
        check(inspected["ok"] and (views or inspected["revision"] == response["revision"]),
              f"{name}: export changed before inspection")
        batch = deepcopy(inspected["batch"])
        check(batch["settings"]["pic"] is True, "missing native relocation mode")
        batch["settings"]["pic"] = False
        same("retained worker instructions", batch, units[name])
        proofs[name] = observations.verify_native(name, inspected, session.tools, session.oracle, session.folder)
        if data.get("transport") == "object":
            check(name in CLASS_READERS.values() and not proofs[name]["generated"], "wrong library object")
            obj = rebuild.regular(session.folder / "batch.o").read_bytes()
            same("original library object", proofs[name]["object"], hashlib.sha256(obj).hexdigest())
            image.with_suffix(f".{name}.o").write_bytes(obj)
        if data.get("transport") == "worker" and name in INSPECTED:
            proofs[name]["definition"] = inspected["definition"]
    image.write_bytes(intrinsics.encode(request))
    record = {"image": compiler.file_digest(image), "order": order, "exports": proofs}
    if data.get("transport") == "object":
        record["objects"] = {name: proof["object"] for name, proof in proofs.items()}
    if data.get("transport") == "native":
        batches = response["aot"]
        same("ordered native units", order, list(batches))
        intrinsics.agree({"jit": request, "aot": batches})
        path = image.with_suffix(".aot.json")
        path.write_bytes(intrinsics.encode(batches))
        record["native"] = {"batches": compiler.file_digest(path)}
    return record


def native_requests(record, path):
    """The only instruction differences are PIC and worker startup visibility."""
    native = record["native"]
    sources = rebuild.regular(path.with_suffix(".aot.json"))
    same("native batches", native["batches"], compiler.file_digest(sources))
    requests = json.loads(sources.read_bytes())
    same("native units", record["order"], list(requests))
    intrinsics.agree({"jit": json.loads(rebuild.regular(path).read_bytes()), "aot": requests})
    return requests


def verify_link(native, batches):
    """Bind every input to the link to its instruction batch and the resulting executable."""
    check(set(native) == {"batches", "objects", "program"}, "missing native link result")
    expected = [hashlib.sha256(intrinsics.encode(value)).hexdigest() for value in batches.values()]
    same("linked object requests", sorted(expected), sorted(native["objects"]))
    check(history.digest(native["program"]) and all(map(history.digest, native["objects"].values())),
          "invalid native executable or object digest")


@contextmanager
def native_files(tools, directory, records, images):
    """Link in disposable storage. The test copies and executes that exact file."""
    keys = {rebuild.digest(row["input"]) for row in records if row["input"].get("transport") == "native"}
    with ExitStack() as stack:
        for key in sorted(keys):
            path = directory / f"{key}.json"
            record = images[key]
            batches = native_requests(record, path)
            scratch = Path(stack.enter_context(tempfile.TemporaryDirectory(dir=directory)))
            objects = intrinsics.emit(tools, batches.values(), scratch)
            binary = path.with_suffix(".native")
            check(not binary.exists() and not binary.is_symlink(), "stale native test executable")
            stack.callback(binary.unlink, missing_ok=True)
            libraries = tools.sdk / "lib"
            inputs = {file.stem: compiler.file_digest(rebuild.regular(file)) for file in objects}
            subprocess.run([tools.linker, *objects, libraries / "libfai_runtime.a", "-o", binary,
                             "-Wl,--gc-sections", f"-L{libraries}", *tools.flags], check=True, timeout=120)
            same("native objects after linking", inputs,
                 {file.stem: compiler.file_digest(rebuild.regular(file)) for file in objects})
            actual = {"batches": record["native"]["batches"], "program": compiler.file_digest(rebuild.regular(binary)),
                      "objects": inputs}
            verify_link(actual, batches)
            if "program" in record["native"]:
                same("repeated native link", record["native"], actual)
            record["native"] = actual
        yield
        for key in keys:
            same("native executable after test", images[key]["native"]["program"],
                 compiler.file_digest(rebuild.regular(directory / f"{key}.native")))


def verify_image(record, names, path, *, linked=False):
    if "contracts" in record:
        return contracts.verify(record, names, path)
    check(compiler.file_digest(rebuild.regular(path)) == record["image"], "retained image bytes changed")
    body = json.loads(path.read_bytes())
    order = record["order"]
    check(body["version"] == 1 and body["libraries"] == body["arguments"] == []
          and body["entry"] == "program_entry_cell" and body["builder"] == "program_builder_cell"
          and order == sorted(set(order)) and "$launcher" in order, "invalid retained image")
    units = dict(zip(order, body["units"], strict=True))
    if "objects" in record:
        same("library object selection", sorted(names), sorted(record["objects"]))
        for name, digest in record["objects"].items():
            check(name in CLASS_READERS.values(), "unexpected library object name")
            obj = rebuild.regular(path.with_suffix(f".{name}.o")).read_bytes()
            check(obj.startswith(b"\x7fELF") and hashlib.sha256(obj).hexdigest() == digest
                  and digest == record["exports"][name]["object"], "changed library object")
            memory.byte_class(name, units[name])
    if "native" in record:
        batches = native_requests(record, path)
        if linked or set(record["native"]) != {"batches"}:
            verify_link(record["native"], batches)
    start = units["$launcher"]
    launchers = [item["name"] for item in start["data"] if item["export"] and not item["writable"]]
    same("retained launcher cells", sorted([body["entry"], body["builder"]]), sorted(launchers))
    scheduled = [sig["name"] for sig in start["imports"]
                 if sig["name"] in {"fai_run_main", "fai_run_main_concurrent"}]
    check(type(body["concurrent"]) is bool and
          scheduled == ["fai_run_main_concurrent" if body["concurrent"] else "fai_run_main"],
          "inconsistent retained worker scheduling")
    same("retained function inventory", sorted(names), sorted(record["exports"]))
    dependencies = memory.dependency_values()
    if dependencies & names:
        check(dependencies <= names, "incomplete dependency value inventory")
        memory.verify_dependencies(units)
    for name, proof in record["exports"].items():
        history.check_object(proof)
        check(history.digest(proof["typed"]), "missing retained type observation")
        unit = units[name]
        if name not in dependencies:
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
            record = images[rebuild.digest(left["input"])]
            check((left["input"].get("transport") == "contracts") == ("contracts" in record),
                  "unexpected contract image path")
            native = left["input"].get("transport") == "native"
            check(native == ("native" in record), "unexpected execution path for retained input")
            check((name in CLASS_READERS) == ("objects" in record), "unexpected embedded object path")
            if name in CLASS_READERS:
                image = record["objects"][CLASS_READERS[name]]
            else:
                image = record["native"]["program"] if native else record["image"]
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


def worker_parents(rows):
    """Each child has to reach its original parent with a distinct input and a measured image."""
    result = {}
    for name, records in rows.items():
        module = name.partition("::")[0]
        observed = [row for row in records if "worker" in row]
        if module in {"closure_escape", "float_layout", "fused_ranges", "fusion_safety"} or name in FAULTS:
            worker = f"{module}::{WORKERS[module][0]}"
            check(len(records) == len(observed) == 1 and observed[0]["worker"] == worker and name != worker
                  and history.digest(observed[0]["image"]), f"{name}: missing child process evidence")
            result.setdefault(worker, {})[name] = rebuild.digest(observed[0]["input"])
        else:
            check(not observed, f"{name}: unexpected child process")
    for module, (child, count) in WORKERS.items():
        key = f"{module}::{child}"
        parents = result.get(key, {})
        check(len(parents) == len(set(parents.values())) == count, f"{key}: missing or repeated parent")
    return result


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


def verify(directory, standard, expected, packages, source_digest):
    index = json.loads(rebuild.regular(directory / "index.json").read_bytes())
    names = sorted(index["cases"])
    check(names and index["seed"] == SEED and history.digest(index["executable"]) and
          history.digest(index["compiler"]), "invalid retained test index")
    inventory_file = rebuild.regular(directory / "cases.txt")
    same("retained test selection", qualified(names), inventory_file.read_text().splitlines())
    same("retained test inventory", expected, compiler.file_digest(inventory_file))
    sources = json.loads(rebuild.regular(directory / "allocation-sources.json").read_bytes())
    same("allocation assertion sources", source_digest, rebuild.digest(sources))
    results = {}
    rss = {}
    sites = {}
    for provider in ("reference", "candidate", "no-static"):
        results[provider] = {}
        for i, name in enumerate(names):
            if provider == "no-static" and name not in STATIC:
                check(provider not in index["cases"][name], "unrequested retained image control")
                continue
            path = rebuild.regular(directory / provider / f"{i:04}.txt")
            same("original assertion log", index["cases"][name][provider], compiler.file_digest(path))
            raw = path.read_bytes()
            if provider == "candidate" and name in STATIC:
                sites[name] = allocation_site(name, raw, sources)
            if name.startswith("memory_measurements::"):
                sample = residency(name, raw)
                if sample is not None:
                    rss.setdefault(name, {})[provider] = sample
            results[provider][name] = receipts(name, raw,
                                                difference=provider == "candidate" and name in STATIC)
    requests, targets, dynamic = programs(results["reference"], standard)
    validate_extensions(requests)
    for data in requests.values():
        if "owners" in data and data["focus"] == "SqliteTest.fai":
            memory.package_scope(data, "SqliteTest", packages)
    if any(map(separate_driver, requests.values())):
        driver = index["libraryFixtures"]
        same("fixture producer", index["compiler"], driver["compiler"])
        same("compiled library additions", hashlib.sha256(memory.fixtures(requests)).hexdigest(), driver["fixtures"])
        same("library entry", compiler.file_digest(memory.FIXTURES / "MemoryImages.fai"), driver["entry"])
        check(history.digest(driver["driver"]), "missing library fixture driver")
    same("retained image selection", sorted(requests), sorted(index["images"]))
    for key, record in index["images"].items():
        verify_image(record, targets[key], directory / "images" / f"{key}.json", linked=True)
    worker_entries(requests, targets, index["images"], directory / "images", results["reference"])
    paired(results["reference"], results["candidate"], index["images"])
    paired(dynamic, results["no-static"], index["images"])
    allocation_controls(results["candidate"])
    check_static(directory / "images", index["images"], results["reference"], dynamic)
    properties = sum("proptest" in name or "prop_test" in name for name in names)
    count = sum(image.get("contracts", 0) for image in index["images"].values())
    return {"count": len(names), "passed": len(names) - len(dynamic), "differences": sorted(dynamic),
            "properties": properties, "programs": len(requests), "failureSites": sites,
            "workers": worker_parents(results["candidate"]), "rssKiB": rss,
            "exports": sum(map(len, targets.values())) - count, "contracts": count, "inventory": expected,
            "index": rebuild.digest(index), "compiler": index["compiler"], "executable": index["executable"]}


def standard(metadata):
    return {"<std>/" + path.removeprefix("std/"): sha for path, sha in metadata["files"].items()
            if path.startswith("std/") and path.endswith(".fai")}


def run(root, tools, oracle, binary, directory, names):
    directory.mkdir()
    for part in ("reference", "images", "candidate", "no-static"):
        (directory / part).mkdir()
    selection = directory / "cases.txt"
    write_selection(selection, names)
    expected = compiler.file_digest(root / "bootstrap/retained-cases.txt")
    same("reviewed image selection", expected, compiler.file_digest(selection))
    rebuild.write(directory / "allocation-sources.json", allocation_sources(root))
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
    validate_extensions(requests)
    print(f"Retained images: {len(names)} original tests on {len(requests)} source/control groups", flush=True)
    images = directory / "images"
    with tempfile.TemporaryDirectory(dir=directory) as tmp, ExitStack() as stack:
        session = cases.Session(stack, tools, oracle, Path(tmp))
        driver = None
        if any(map(separate_driver, requests.values())):
            driver = memory.build(root, tools, requests, Path(tmp))
            index["libraryFixtures"] = driver[1]
        for key, data in requests.items():
            record = prepare(session, data, exports[key], images / f"{key}.json", driver=driver)
            verify_image(record, exports[key], images / f"{key}.json")
            index["images"][key] = record
    for i, name in enumerate(names):
        log = directory / "candidate" / f"{i:04}.txt"
        with native_files(tools, images, original[name], index["images"]):
            replay = invoke(binary, name, log, images, original=original[name])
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
    packages = {name: rebuild.inventory(root / "packages" / name / "src") for name in ("sql", "sqlite", "uuid")}
    return verify(directory, source, expected, packages, rebuild.digest(allocation_sources(root)))
