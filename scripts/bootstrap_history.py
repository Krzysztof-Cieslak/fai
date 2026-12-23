"""Replay complete source revisions from the Rust incremental verifier."""

import hashlib
from pathlib import Path
import re
import tempfile

from bootstrap_native import check
import bootstrap_observations as observations
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import bootstrap_scalar as scalar


SUITES = {"incremental": "sourceEdits", "parse_queries": "parseEdits", "bounds_safety": "backendEdits",
          "resolve_queries": "resolveEdits", "type_queries": "typeEdits",
          "backend_incremental": "backendEdits", "reuse": "backendEdits"}
# These integration binaries also contain independent runtime or driver tests.
# Select the verifier cases explicitly so those other tests cannot acquire
# apparent coverage just by sharing a Cargo target.
EXTRA = {
    "borrowed_buffer_scans": ("buffer_scan_edits_preserve_incremental_ownership",),
    "borrowed_result_inputs": ("changing_the_parameter_ownership_matches_a_clean_native_caller",),
    "bytes": ("byte_reader_edits_match_clean_incremental_results",),
    "compact_construction": ("changing_a_uniform_slot_to_a_float_matches_clean_compilation",
                             "changing_a_four_field_layout_matches_clean_compilation"),
    "compact_data": ("inspected_slot_body_edits_match_clean_generation", "prefix_count_edits_match_clean_fusion"),
    "comparison_totality": ("comparison_safety_edits_match_clean_analysis",),
    "concat_folds": ("concat_body_edits_match_clean_fusion",),
    "constants": ("constant_edits_match_clean_native_output",),
    "consume_fields": ("changing_the_parent_layout_matches_clean_compilation",),
    "exported_reachability": ("interface_visibility_edits_match_clean_checks",),
    "forcing_effects": ("private_initializer_effect_edits_match_clean_inference",),
    "generated_loop_facts": ("generated_loop_fact_edits_match_clean_bundles",),
    "http_headers": ("header_reader_edits_match_clean_compilation",),
    "initializer_order": ("a_changed_initializer_arity_invalidates_alias_propagation",),
    "interface_choices": ("method_and_condition_edits_match_clean_objects",),
    "interface_instances": ("lexical_interface_edits_match_clean_resolution_and_inference",),
    "literal_patterns": ("equivalent_literal_edits_match_clean_diagnostics",),
    "locality": ("helper_summary_edits_match_clean_whole_program_analysis",
                 "body_edits_produce_the_same_report_incrementally_and_clean"),
    "match_fallthrough": ("editing_a_nested_pattern_matches_clean_compilation",),
    "merge_reuse": ("merge_edits_match_clean_reference_counting",
                    "adding_a_data_alias_matches_clean_reference_counting"),
    "mutual_reuse": ("changing_only_the_wider_members_parameter_layout_matches_clean_lowering",
                     "changing_mutual_group_membership_matches_clean_reuse_signatures"),
    "opaque_aliases": ("representation_edits_match_clean_abstract_types_and_native_abis",),
    "ordered_arrays": ("same_type_map_callback_edits_match_clean_generation",
                       "named_map_callback_edits_match_clean_generation",
                       "callback_edits_match_clean_loop_generation"),
    "owned_returns": ("a_return_layout_edit_recompiles_the_caller_like_a_clean_build",),
    "permuted_operands": ("operand_edits_match_clean_objects",),
    "primitive_forwarding": ("adding_argument_work_invalidates_the_forwarder",),
    "source_origin": ("source_origin_survives_incremental_membership_edits",),
    "string_indices": ("a_change_from_slicing_to_consuming_rebuilds_the_callers_ownership",),
    "syntax_nesting": ("nesting_edits_match_clean_diagnostics",),
    "temporary_decimal": ("changing_a_reader_to_an_escape_matches_clean_emission",),
    "text_slicing": ("slice_borrowing_edits_match_clean_compilation",
                     "swapped_slice_bounds_match_clean_native_objects_in_both_directions"),
    "union_returns": ("adding_a_resource_variant_changes_the_abi_and_rebuilds_the_caller",
                      "a_hidden_resource_variant_invalidates_the_caller_with_the_same_public_signature"),
}
SUITES.update(dict.fromkeys(EXTRA, "backendEdits"))
SUITES.update(dict.fromkeys(("forcing_effects", "exported_reachability", "interface_instances",
                             "literal_patterns"), "typeEdits"))
SUITES.update(source_origin="sourceEdits", syntax_nesting="parseEdits")
KINDS = frozenset(SUITES.values())
ESCAPE = "crates/fai-rc/src/escape/tests.rs"
ESCAPE_EDIT = "escape::tests::arity_profile_changes_update_callers_and_match_clean_analysis"
FACTORY_EDIT = "simplify::choices::tests::an_ineligible_factory_body_edit_cuts_off_before_its_caller"
DISPATCH_EDIT = "simplify::choices::tests::cross_file_factory_bodies_remain_firewalled"
TOTALITY_EDIT = "fuse::tests::element_totality_edits_cut_off_or_update_fusion_as_needed"
COMPOSITION_EDIT = "tests::simplify::caf_body_edit_resimplifies_caller_but_not_recognition"
REMOTE_EDIT = "constant_tests::cross_file_constant_edits_preserve_the_body_firewall"
CORE_EDITS = {
    REMOTE_EDIT: ("constant_tests", "M.run", [False]),
    "constant_tests::unrelated_constant_edits_cut_off_before_caller_reduction": ("constant_tests", "M.run", [False]),
    "constant_tests::ineligible_initializer_edits_cut_off_before_caller_reduction": ("constant_tests", "M.run", [False]),
    FACTORY_EDIT: ("choices", "M.run", [False]),
    DISPATCH_EDIT: ("choices", "M.run", [False]),
    TOTALITY_EDIT: ("fuse", "M.run", [False, True]),
    "fuse::tests::switching_range_kind_matches_clean_fusion": ("fuse", "M.run", [True]),
    COMPOSITION_EDIT: ("tests", "M.run", [True]),
    "tests::simplify::const_argument_edit_matches_clean_reduction": ("tests", "M.f", [True]),
    "tests::simplify::const_comment_edit_cuts_off_before_helper_inlining": ("tests", "M.f", [False]),
}


def library_edit(name, entry):
    if entry["kind"] != "backendEdits":
        return False
    test = entry["test"]
    if name == "fai-rc":
        return test == ESCAPE_EDIT and entry["origin"] == ESCAPE
    if name == "fai-core" and test in CORE_EDITS:
        return entry["origin"] == f"crates/fai-core/src/{CORE_EDITS[test][0]}.rs"
    return False


def inspected_definition(case):
    if case["origin"] == ESCAPE:
        return "Caller.make"
    if case["test"] in CORE_EDITS:
        return CORE_EDITS[case["test"]][1]
    return None


def selected(binary, available):
    targets = EXTRA.get(binary.removeprefix("fai-tests::")) if binary.startswith("fai-tests::") else None
    if targets is None:
        return available
    check(len(set(targets)) == len(targets) and set(targets) <= set(available),
          f"{binary}: missing or duplicate incremental tests: {set(targets) - set(available)}")
    return sorted(targets)


def revisions(case):
    """Labels are stable identities only, never host paths."""
    check(case["kind"] in KINDS and not case["name"] and case["library"] in {"bare", "sdk"}
          and case["files"] and case["expected"] and case["focus"] == case["files"][0][0],
          "invalid edit recording")
    rows = [case["files"], *case["expected"]]
    for group in rows:
        names = set()
        check(isinstance(group, list) and (group or case["kind"] == "sourceEdits"), "missing source group")
        for label, text in group:
            check(isinstance(label, str) and label and isinstance(text, str) and label not in names,
                  "duplicate or invalid revision input")
            names.add(label)
    check(any(group != rows[0] for group in rows[1:]), "no input changed in the revision sequence")
    return rows


def write(directory, files, group):
    paths = []
    for label, text in group:
        path = files.setdefault(label, directory / f"s{len(files)}.fai")
        if not path.exists() or path.read_bytes() != text.encode():
            path.write_bytes(text.encode())
        paths.append(path)
    for label in files.keys() - {label for label, _ in group}:
        files[label].unlink(missing_ok=True)
    return paths


def view(row):
    """Only revision identifiers and query work vary between warm and clean runs."""
    return {key: value for key, value in row.items()
            if key not in {"revision", "retained", "executions", "edges", "work"}}


def collect(row, case, group, paths):
    """Require every registered user source, including malformed input, in declaration order."""
    check(row["ok"] == (not row["diagnostics"]), "inconsistent revision diagnostics")
    same("active sources", sorted(map(str, paths)), sorted(row["membership"]))
    same("source order", list(map(str, paths)), [doc["path"] for doc in row["sources"]])
    documents = []
    for (label, text), doc in zip(group, row["sources"], strict=True):
        same("source contents", hashlib.sha256(text.encode()).hexdigest(), doc["sha256"])
        same("source line count", text.count("\n") + 1, doc["lines"])
        check(isinstance(doc["tree"], dict) and isinstance(doc["items"], list),
              "missing syntax or incremental item tree")
        if case["kind"] in {"resolveEdits", "typeEdits", "backendEdits"} and row["ok"]:
            check("module" in doc and isinstance(doc["dependencies"], dict) and "locations" in doc,
                  "missing resolved dependencies or locations")
        documents.append({"label": label, "sha256": doc["sha256"], "lines": doc["lines"],
                          "observation": rebuild.digest(doc)})
    if case["kind"] in {"backendEdits", "resolveEdits"}:
        same("checked revision", [], row["diagnostics"])
    return {"documents": documents, "frontend": rebuild.digest(view(row)),
            "bindings": sorted(row["bindings"]), "definitions": {}}


def observe(session, process, case, group, paths, request, events=None):
    action = "inspect-bare" if case["library"] == "bare" else "inspect"
    reply = request(process, "inspect-revision", [case["library"], *paths])
    result = collect(reply, case, group, paths)
    work = reply["executions"]
    check(reply["work"]["evictions"] == 0, "evicted queries in a small source group")
    if case["kind"] == "backendEdits":
        check(result["bindings"], "an incremental backend check must emit code")
        for name in result["bindings"]:
            row = request(process, action, [name, *paths])
            same("definition after an edit", True, row["ok"])
            same("unchanged revision", reply["revision"], row["revision"])
            same("complete binding group", result["bindings"], sorted(row["bindings"]))
            check(row["work"]["evictions"] == 0, "evicted backend queries")
            proof = observations.verify_native(name, row, session.tools, session.oracle, session.folder)
            if inspected_definition(case):
                if events is not None:
                    events.extend(row["work"]["events"])
                if name == inspected_definition(case):
                    proof["definition"] = row["definition"]
                    for symbol, child in proof["generated"].items():
                        child["definition"] = row["generated"][symbol]["definition"]
            result["definitions"][name] = {"reply": rebuild.digest(view(row)), **proof}
            work += row["work"]["executions"]
        if case["origin"] == "crates/fai-tests/tests/locality.rs":
            locality = request(process, "inspect-locality", paths)
            same("locality revision", reply["revision"], locality["revision"])
            result["locality"] = locality_report(locality, result["definitions"])
            work += locality["executions"]
    return result, work, reply["revision"]


def locality_report(row, definitions):
    check(row["ok"] and row["converged"] and 0 < row["rounds"] <= 12, "incomplete locality analysis")
    names = set(definitions)
    names.update(name for item in definitions.values() for name in item["generated"])
    keys = [tuple(item["key"]) for item in row["local"]]
    same("local and interprocedural reports", keys, [item["key"] for item in row["program"]])
    check(keys and len(keys) == len(set(keys)) and {k[0] for k in keys} == names
          and all((name, -1) in keys for name in names), "missing locality report")
    for first, second in zip(row["local"], row["program"], strict=True):
        same("locality site order", [s[:4] for s in first["sites"]], [s[:4] for s in second["sites"]])
        check(all(k in first and k in second for k in ("fields", "limited", "publishes", "result", "work")),
              "missing locality facts")
    return rebuild.digest(view(row))


def digest(value):
    return isinstance(value, str) and re.fullmatch("[a-f0-9]{64}", value)


def check_object(proof):
    check(type(proof["blocks"]) is int and proof["blocks"] > 0 and
          all(digest(proof[key]) for key in ("object", "owned", "batch", "worker")), "incomplete native revision")


def validate(case, evidence):
    rows = revisions(case)
    same("revision count", len(rows), len(evidence["answer"]))
    previous = {}
    last_revision, last_sources = None, None
    objects = 0
    for group, answer, stats in zip(rows, evidence["answer"], evidence["work"], strict=True):
        key = rebuild.digest(group)
        same("revision input", group, answer["files"])
        current = answer["warm"]
        same("incremental and clean revision", current, answer["clean"])
        same("repeated revision", rebuild.digest(current), stats["cached"])
        same("reverted revision", previous.setdefault(key, current), current)
        check(digest(current["frontend"]), "missing frontend observation")
        same("source membership", len(group), len(current["documents"]))
        for (label, text), doc in zip(group, current["documents"], strict=True):
            same("source snapshot", [label, hashlib.sha256(text.encode()).hexdigest(), text.count("\n") + 1],
                 [doc["label"], doc["sha256"], doc["lines"]])
            check(digest(doc["observation"]), "missing source observation")
        revision = stats["revision"]
        sources = dict(group)
        check(type(revision) is int and revision >= 0 and
              (last_revision is None or (revision == last_revision if sources == last_sources
                                         else revision > last_revision)), "invalid revision advance")
        last_revision, last_sources = revision, sources
        check(stats["cachedWork"] == 0 and stats["cleanWork"] > 0 and stats["warmWork"] >= 0,
              "invalid clean or repeated revision work")
        definitions = current["definitions"]
        check(bool(definitions) == (case["kind"] == "backendEdits"), "missing or unexpected backend checks")
        if definitions:
            same("every native binding", current["bindings"], sorted(definitions))
        if case["origin"] == "crates/fai-tests/tests/locality.rs":
            check(digest(current["locality"]), "missing locality comparison")
        for definition in definitions.values():
            check_object(definition)
            check(digest(definition["typed"]) and digest(definition["reply"]), "missing typed IR")
            for generated in definition["generated"].values():
                check_object(generated)
            objects += 1 + len(definition["generated"])
    if case["origin"] == ESCAPE:
        check(case["test"] == ESCAPE_EDIT and case["kind"] == "backendEdits" and len(rows) == 3,
              "unexpected escape history")
        definitions = []
        for record in evidence["answer"]:
            item = record["warm"]["definitions"]["Caller.make"]
            same("caller ownership bytes", item["owned"], rebuild.digest(item["definition"]))
            definitions.append(item["definition"])
        same("comment preserves the caller", definitions[0], definitions[1])
        same("callback storage", ["stack", "stack", "heap"],
             [only_closure(fn) for fn in definitions])
        same("dependent ownership query", [True, False, True],
             [{"ownership": "Caller.make"} in r["events"] for r in evidence["work"]])
    if case["test"] in CORE_EDITS:
        check_core_edits(case, evidence)
    return {case["kind"]: len(rows), "editedObjects": objects}


def check_core_edits(case, evidence):
    test = case["test"]
    _, name, changes = CORE_EDITS[test]
    check(library_edit("fai-core", case) and len(evidence["answer"]) == len(changes) + 1,
          "invalid Core revision sequence")
    versions, operations = [], []
    for row in evidence["answer"]:
        caller = row["warm"]["definitions"][name]
        definitions = {name: caller, **caller["generated"]}
        check(name not in caller["generated"], "recursive alias in generated definitions")
        for symbol, proof in definitions.items():
            same("edited function identity", symbol, ".".join(proof["definition"]["id"]))
            same("edited ownership bytes", proof["owned"], rebuild.digest(proof["definition"]))
        versions.append({key: proof["owned"] for key, proof in definitions.items()})
        operations.append([s[3] for proof in definitions.values() for b in proof["definition"]["entry"]["blocks"]
                           for s in b["steps"] if s[0] == "eval"])
    same("caller and generated loop changes", changes, [a != b for a, b in zip(versions, versions[1:])])
    same("caller lowering after edits", changes,
         [{"lower": name} in step["events"] for step in evidence["work"][1:]])
    if test == TOTALITY_EDIT:
        same("partial callback keeps the map", [False, False, True],
             [["call", ["List", "map"]] in ops for ops in operations])
    if test == COMPOSITION_EDIT:
        check(["literal", 5] in operations[1] and ["literal", 3] in operations[0],
              "edited partial argument did not reach the caller")
    if test == REMOTE_EDIT:
        check(all(["call", ["A", "value"]] in ops for ops in operations),
              "cross-module constant lost its forcing boundary")
    if test == DISPATCH_EDIT:
        check(all(["call", ["Factory", "make"]] in ops and ["apply"] in ops and
                  any(op[0] == "field" for op in ops) for ops in operations),
              "cross-module factory lost dynamic dispatch")


def only_closure(definition):
    [(local, storage)] = definition["entry"]["closures"]
    [binding] = [s for block in definition["entry"]["blocks"] for s in block["steps"]
                 if s[0] == "eval" and s[1] == local]
    check(binding[3][0] == "closure" and binding[4], "missing captured callback")
    return storage


def replay(session, case, request):
    """Start each clean comparison with a new process and a separate artifact directory."""
    session.last = None
    rows, work = [], []
    with tempfile.TemporaryDirectory(dir=session.folder) as tmp:
        root, files = Path(tmp), {}
        warm = session.process("default")

        def workspace(_, mode, path):
            return session.tools("workspace", mode, path)

        for i, group in enumerate(revisions(case)):
            paths = write(root, files, group)
            events = []
            current, count, revision = observe(session, warm, case, group, paths, request, events)
            repeated, cached, again = observe(session, warm, case, group, paths, request)
            same("no edit between repeated reads", revision, again)
            same("repeated revision", current, repeated)
            with scalar.session(workspace, root / f"clean-{i}") as clean:
                reference, cold, _ = observe(session, clean, case, group, paths, request)
            rows.append({"files": group, "warm": current, "clean": reference})
            work.append({"revision": revision, "warmWork": count, "cached": rebuild.digest(repeated),
                         "cachedWork": cached, "cleanWork": cold})
            if inspected_definition(case):
                work[-1]["events"] = events
    evidence = {"answer": rows, "work": work}
    try:
        return validate(case, evidence), evidence
    except observations.Difference as delta:
        # Retain both independent answers so the Rust equality assertion
        # sees the differing revision as well.
        return {}, {**evidence, "difference": vars(delta)}
