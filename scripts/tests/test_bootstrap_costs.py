"""A disabled optimization must reach the intended Fai allocation assertion."""

from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_costs as costs
import bootstrap_verify as verify


class CostControls(unittest.TestCase):
    def setUp(self):
        self.mode = "no-reuse"
        self.site = ("tests/Owners.fai", {"line": 42, "column": 3}, "a private list")
        path, location, title = self.site
        self.failure = {"kind": "assertion", "context": ["mapList 50", "fresh allocations"],
                        "expected": "50", "actual": "100"}
        self.event = {"source": {"file": path, "origin": "user"}, "location": deepcopy(location),
                      "path": ["measure", title], "kind": "test", "status": "failed",
                      "failures": [self.failure]}
        self.report = {"schemaVersion": 2, "ok": False, "total": 1, "focused": False,
                       "summary": {"failed": 1}, "diagnostics": [{"code": "FAI6009"}],
                       "events": [self.event]}

    def detect(self, status=1, stderr=b""):
        task = subprocess.CompletedProcess([], status, json.dumps(self.report).encode(), stderr)
        return costs.detected(self.mode, self.site, task)

    def test_controls_select_distinct_existing_source_cases(self):
        selected = costs.declarations(costs.compiler.ROOT / "compiler/perceus", costs.CONTROLS)
        self.assertEqual(len({(file, name) for file, _, name in selected.values()}), len(costs.CONTROLS))

    def callback_entries(self):
        def sample(enabled):
            def entry(symbol):
                return {"blocks": 8 if enabled else 4, "entry": {"name": "loop"},
                        "imports": [symbol + "_borrowed" if enabled else symbol],
                        "dupCalls": 0 if enabled else 1}
            functions = {"CallbackEntries.walk": entry("fai_apply_one"),
                         "CallbackEntries.fold": entry("fai_apply_n")}
            return {"native": functions, "objects": dict.fromkeys(functions, enabled),
                    "counters": {"allocations": 0}, "signatures": "t", "locals": "l"}
        return sample(True), sample(False)

    def test_callback_guard_preserves_borrowing_on_both_fallbacks(self):
        verify.controls("CallbackEntries", *self.callback_entries())

    def test_callback_fallback_cannot_consume_a_loan(self):
        on, off = self.callback_entries()
        on["native"]["CallbackEntries.fold"]["imports"] = ["fai_apply_n"]
        with self.assertRaisesRegex(ValueError, "retained callback"):
            verify.controls("CallbackEntries", on, off)

    def test_callback_control_must_expose_the_saved_duplicate(self):
        on, off = self.callback_entries()
        off["native"]["CallbackEntries.walk"]["dupCalls"] = 0
        with self.assertRaisesRegex(ValueError, "retained callback"):
            verify.controls("CallbackEntries", on, off)

    def test_allocation_increase(self):
        self.assertEqual(self.detect(), [(50, 100)])

    def test_other_case_in_the_same_suite(self):
        self.event["path"][-1] = "another private list"
        with self.assertRaisesRegex(ValueError, "wrong failed case"):
            self.detect()

    def test_same_name_at_another_site(self):
        self.event["location"]["line"] += 1
        with self.assertRaisesRegex(ValueError, "wrong failed case"):
            self.detect()

    def test_worker_crash(self):
        self.report["diagnostics"][0]["code"] = "FAI6003"
        with self.assertRaisesRegex(ValueError, "single failed test"):
            self.detect()

    def test_stderr_cannot_be_ignored(self):
        with self.assertRaisesRegex(ValueError, "exit"):
            self.detect(stderr=b"runtime error")

    def test_passing_exit_cannot_be_used_as_a_failure(self):
        with self.assertRaisesRegex(ValueError, "exit 0"):
            self.detect(status=0)

    def test_an_additional_wrong_answer_fails_the_control(self):
        self.event["failures"].append({**self.failure, "context": ["mapList 50"],
                                       "expected": "1325\n", "actual": "0\n"})
        with self.assertRaisesRegex(ValueError, "unexpected failure"):
            self.detect()

    def test_count_decrease_is_not_loss_of_reuse(self):
        self.failure["actual"] = "12"
        with self.assertRaisesRegex(ValueError, "did not increase"):
            self.detect()

    def test_unrelated_high_water_mark_change(self):
        self.failure["context"][-1] = "peak live bytes"
        with self.assertRaisesRegex(ValueError, "no allocation assertion"):
            self.detect()

    def test_leak_does_not_confirm_an_allocation_change(self):
        self.event["failures"].append({**self.failure, "kind": "error",
                                       "message": "the workload did not release all of its owners"})
        with self.assertRaisesRegex(ValueError, "unexpected failure"):
            self.detect()


class NativeControls(unittest.TestCase):
    def suspensions(self):
        native = {f"Suspensions.{key}": {"imports": []}
                  for key in ("step", "saved", "wide", "change")}
        objects = {f"Suspensions.{key}": "same"
                   for key in ("wider", "extra", "supplied", "shared", "expose")}
        enabled = {"native": native, "objects": objects, "signatures": "t", "locals": "l",
                   "counters": {"allocations": 10001, "closureAllocations": 1}}
        disabled = deepcopy(enabled)
        disabled["counters"] = {"allocations": 20001, "closureAllocations": 10001}
        for entry in disabled["native"].values():
            entry["imports"].append("fai_make_closure")
        return enabled, disabled

    def test_suspensions_can_remove_closures_without_extra_state_cells(self):
        verify.controls("Suspensions", *self.suspensions())

    def test_replacing_each_closure_with_an_extra_cell_fails(self):
        on, off = self.suspensions()
        on["counters"]["allocations"] += 10000
        with self.assertRaisesRegex(ValueError, "one allocation per step"):
            verify.controls("Suspensions", on, off)

    def test_suspension_control_checks_the_widest_supported_environment(self):
        on, off = self.suspensions()
        on["native"]["Suspensions.wide"]["imports"].append("fai_make_closure")
        with self.assertRaisesRegex(ValueError, "embedded environment"):
            verify.controls("Suspensions", on, off)

    def test_escaping_projection_keeps_its_original_storage(self):
        on, off = self.suspensions()
        on["objects"]["Suspensions.expose"] = "changed"
        with self.assertRaisesRegex(ValueError, "ordinary storage"):
            verify.controls("Suspensions", on, off)

    def changing_state(self):
        native = {f"ChangingState.{key}": {"entry": key, "imports": ["fai_take_fields"], "selfCalls": 0}
                  for key in ("step", "ordered")}
        enabled = {"native": native, "objects": {"ChangingState.save": "kept"},
                   "signatures": "t", "locals": "l", "counters": {"allocations": 1}}
        disabled = deepcopy(enabled)
        disabled["counters"]["allocations"] += 2 * 4097 + 8192 + 8193
        for entry in disabled["native"].values():
            entry["imports"].extend(["fai_make_compact1", "fai_make_compact3"])
        return enabled, disabled

    def test_a_loop_can_carry_a_private_union(self):
        verify.controls("ChangingState", *self.changing_state())

    def test_a_changed_entry_fails_the_private_loop_control(self):
        enabled, disabled = self.changing_state()
        enabled["native"]["ChangingState.step"]["entry"] = "other"
        with self.assertRaisesRegex(ValueError, "calling convention"):
            verify.controls("ChangingState", enabled, disabled)

    def test_a_surviving_cell_fails_the_private_loop_control(self):
        enabled, disabled = self.changing_state()
        enabled["native"]["ChangingState.ordered"]["imports"].append("fai_make_compact3")
        with self.assertRaisesRegex(ValueError, "initial field transfer"):
            verify.controls("ChangingState", enabled, disabled)

    def test_a_changed_snapshot_fails_the_private_loop_control(self):
        enabled, disabled = self.changing_state()
        enabled["objects"]["ChangingState.save"] = "changed"
        with self.assertRaisesRegex(ValueError, "retaining the old state"):
            verify.controls("ChangingState", enabled, disabled)

    def test_too_few_saved_cells_fail_the_private_loop_control(self):
        enabled, disabled = self.changing_state()
        enabled["counters"]["allocations"] += 1
        with self.assertRaisesRegex(ValueError, "still built a state cell"):
            verify.controls("ChangingState", enabled, disabled)

    def result_reader(self):
        native = {"BorrowedResults.Store.read": {"entry": {"name": "get"}},
                  "BorrowedResults.Reader.matches": {"imports": ["loan"], "dupCalls": 0, "dropCalls": 0},
                  "BorrowedResults.Reader.replace": {"imports": ["get"]}}
        enabled = {"native": native, "signatures": "t", "locals": "l",
                   "counters": {"allocations": 10, "arrayCopies": 1}}
        disabled = deepcopy(enabled)
        disabled["native"]["BorrowedResults.Reader.matches"].update(imports=["get"], dupCalls=1, dropCalls=2)
        return enabled, disabled

    def test_accessor_loan_removes_counts_but_keeps_ordinary_callers(self):
        verify.controls("BorrowedResults", *self.result_reader())

    def test_an_unowned_escaping_result_fails_the_accessor_control(self):
        enabled, disabled = self.result_reader()
        enabled["native"]["BorrowedResults.Reader.replace"]["imports"] = ["loan"]
        with self.assertRaisesRegex(ValueError, "ordinary entry"):
            verify.controls("BorrowedResults", enabled, disabled)

    def test_a_leftover_release_fails_the_accessor_control(self):
        enabled, disabled = self.result_reader()
        enabled["native"]["BorrowedResults.Reader.matches"]["dropCalls"] = 1
        with self.assertRaisesRegex(ValueError, "both the result and its field"):
            verify.controls("BorrowedResults", enabled, disabled)

    def test_an_extra_copy_fails_the_accessor_control(self):
        enabled, disabled = self.result_reader()
        enabled["counters"]["arrayCopies"] += 1
        with self.assertRaisesRegex(ValueError, "update behavior"):
            verify.controls("BorrowedResults", enabled, disabled)

    def test_every_qualification_fixture_has_an_answer_and_a_control(self):
        fixtures = Path(__file__).resolve().parents[2] / "bootstrap/fixtures/qualification"
        self.assertEqual({path.stem for path in fixtures.glob("*.fai")}, verify.CASES.keys())

    def test_an_unknown_fixture_cannot_reuse_another_control(self):
        result = {"signatures": "t", "locals": "l", "counters": {"allocations": 1}}
        with self.assertRaisesRegex(ValueError, "missing native control"):
            verify.controls("Unclassified", result, result)

    def ordered_difference(self):
        native = {"Set.differenceList": {"imports": ["onto", "exclude"]},
                  "Set.toListOnto": {"entry": {"name": "onto"}}}
        direct = {"native": native, "signatures": "t", "locals": "l", "counters": {"allocations": 8194}}
        ordinary = deepcopy(direct)
        ordinary["native"] = {"Set.difference": {}, "Set.toList": {}}
        ordinary["counters"]["allocations"] += 8 * 4097
        return direct, ordinary

    def test_ordered_difference_requires_one_library_worker(self):
        verify.controls("OrderedDifference", *self.ordered_difference())

    def test_a_materialized_difference_cannot_pass_as_direct(self):
        direct, ordinary = self.ordered_difference()
        direct["native"]["Set.difference"] = {}
        with self.assertRaisesRegex(ValueError, "ordered difference worker"):
            verify.controls("OrderedDifference", direct, ordinary)

    def test_an_empty_exclusion_must_bypass_the_split_worker(self):
        direct, ordinary = self.ordered_difference()
        direct["native"]["Set.differenceList"]["imports"].remove("onto")
        with self.assertRaisesRegex(ValueError, "empty exclusion"):
            verify.controls("OrderedDifference", direct, ordinary)

    def test_missing_split_savings_fail_the_ordered_difference_control(self):
        direct, ordinary = self.ordered_difference()
        direct["counters"]["allocations"] += 1
        with self.assertRaisesRegex(ValueError, "temporary split results"):
            verify.controls("OrderedDifference", direct, ordinary)

    def list_folds(self):
        native = {"List.foldl": {"entry": {"name": "fold"}}, "List.map": {"entry": {"name": "map"}},
                  "OrderedList.ordered": {"imports": ["map", "fold"]},
                  "OrderedList.computed": {"imports": ["fold"]}, "OrderedList.floats": {"imports": ["fold"]}}
        plain = {"native": native,
                 "signatures": "t", "locals": "l", "counters": {"allocations": 32769}}
        direct = deepcopy(plain)
        direct["native"]["OrderedList.ordered"]["imports"] = ["map", "ordered-loop"]
        direct["native"]["OrderedList.floats"]["imports"] = ["float-loop"]
        direct["native"]["OrderedList.floats$loop$1"] = {"imports": ["fai_drop"]}
        direct["counters"]["allocations"] = 1
        return direct, plain

    def test_ordered_list_control_specializes_only_the_new_loop(self):
        verify.controls("OrderedList", *self.list_folds())

    def test_ordered_list_control_detects_indirect_calls(self):
        on, off = self.list_folds()
        on["native"]["OrderedList.floats$loop$1"]["imports"].append("fai_apply_n_borrowed")
        with self.assertRaisesRegex(ValueError, "Float accumulator"):
            verify.controls("OrderedList", on, off)

    def test_ordered_list_control_detects_a_missing_producer(self):
        on, off = self.list_folds()
        on["native"]["OrderedList.ordered"]["imports"].remove("map")
        with self.assertRaisesRegex(ValueError, "effectful producer"):
            verify.controls("OrderedList", on, off)

    def test_ordered_list_control_requires_removing_every_result_box(self):
        on, off = self.list_folds()
        on["counters"]["allocations"] += 1
        with self.assertRaisesRegex(ValueError, "result box"):
            verify.controls("OrderedList", on, off)

    def enumerations(self):
        native = {f"HashEnumerations.scan$loop${i}": {"imports": []} for i in range(4)}
        fast = {"native": native, "signatures": "t", "locals": "l", "counters": {"allocations": 50}}
        slow = deepcopy(fast)
        slow["native"].update({"HashDict.toList": {}, "HashSet.toList": {}})
        slow["counters"]["allocations"] += 393_312
        return fast, slow

    def test_hash_enumeration_control_keeps_the_list_loops(self):
        verify.controls("HashEnumerations", *self.enumerations())

    def test_generic_callback_cannot_pass_the_enumeration_control(self):
        fast, slow = self.enumerations()
        slow["native"]["HashEnumerations.scan$loop$0"]["imports"].append("fai_apply_n_borrowed")
        with self.assertRaisesRegex(ValueError, "specialized fold callbacks"):
            verify.controls("HashEnumerations", fast, slow)

    def test_an_enumerator_cannot_survive_in_the_direct_program(self):
        fast, slow = self.enumerations()
        fast["native"]["HashSet.toList"] = {}
        with self.assertRaisesRegex(ValueError, "materialize the hash enumerations"):
            verify.controls("HashEnumerations", fast, slow)

    def test_a_remaining_dictionary_pair_fails_the_allocation_check(self):
        fast, slow = self.enumerations()
        fast["counters"]["allocations"] += 1
        with self.assertRaisesRegex(ValueError, "dictionary pair allocations"):
            verify.controls("HashEnumerations", fast, slow)

    def branches(self, cost):
        entry = {"imports": ["fai_reset_fields", "fai_free"], "selfCalls": 0, "dupCalls": 0}
        return {"native": {"BranchFields.eval": entry}, "signatures": "t", "locals": "l",
                "counters": {"allocations": cost}}

    def test_recursive_branch_transfers_survive_the_static_control(self):
        verify.controls("BranchFields", self.branches(100024), self.branches(200038))

    def test_dropping_the_cell_does_not_transfer_storage(self):
        changed = self.branches(100024)
        changed["native"]["BranchFields.eval"]["imports"] = ["fai_take_fields", "fai_free"]
        with self.assertRaisesRegex(ValueError, "reusable child transfers"):
            verify.controls("BranchFields", changed, self.branches(200038))

    def test_last_pop_must_transfer_the_parent(self):
        changed = self.branches(100024)
        changed["native"]["BranchFields.eval"]["dupCalls"] = 1
        with self.assertRaisesRegex(ValueError, "reusable child transfers"):
            verify.controls("BranchFields", changed, self.branches(200038))

    def test_scalar_transfer_must_release_its_shell(self):
        changed = self.branches(200038)
        changed["native"]["BranchFields.eval"]["imports"] = ["fai_reset_fields"]
        with self.assertRaisesRegex(ValueError, "reusable child transfers"):
            verify.controls("BranchFields", self.branches(100024), changed)

    def test_static_savings_cannot_hide_a_recursive_branch_call(self):
        changed = self.branches(200038)
        changed["native"]["BranchFields.eval"]["selfCalls"] = 1
        with self.assertRaisesRegex(ValueError, "reusable child transfers"):
            verify.controls("BranchFields", self.branches(100024), changed)

    def visits(self, extra, recursive):
        entries = {"ReturnVisits." + name: {"selfCalls": int(recursive)}
                   for name in ("value", "height", "run", "combine", "count", "any", "nested", "difference")}
        entries["ReturnVisits.difference"]["dupCalls"] = 0 if recursive else 2
        return {"native": entries, "signatures": "t", "locals": "l",
                "counters": {"allocations": 24599 + extra}}

    def test_return_storage_includes_only_the_shared_prefix(self):
        verify.controls("ReturnVisits", self.visits(8160, False), self.visits(0, True))

    def test_a_missing_shared_prefix_is_observable(self):
        with self.assertRaisesRegex(ValueError, "shared return storage"):
            verify.controls("ReturnVisits", self.visits(8192, False), self.visits(0, True))

    def test_a_recursive_call_cannot_claim_the_buffer_savings(self):
        with self.assertRaisesRegex(ValueError, "private jumps"):
            verify.controls("ReturnVisits", self.visits(8160, True), self.visits(0, True))

    def test_a_sibling_search_must_remove_the_first_call(self):
        changed = self.visits(8160, False)
        changed["native"]["ReturnVisits.any"]["selfCalls"] = 1
        with self.assertRaisesRegex(ValueError, "ReturnVisits.any"):
            verify.controls("ReturnVisits", changed, self.visits(0, True))

    def test_nested_products_cannot_silently_lose_their_loop(self):
        changed = self.visits(8160, False)
        changed["native"]["ReturnVisits.nested"]["selfCalls"] = 3
        with self.assertRaisesRegex(ValueError, "ReturnVisits.nested"):
            verify.controls("ReturnVisits", changed, self.visits(0, True))

    def test_overflow_needs_both_owner_acquisitions(self):
        changed = self.visits(8160, False)
        changed["native"]["ReturnVisits.difference"]["dupCalls"] = 1
        with self.assertRaisesRegex(ValueError, "retained traversal overflow"):
            verify.controls("ReturnVisits", changed, self.visits(0, True))

    def rotations(self, supplied, cost):
        def entry(arity):
            return {"entry": {"params": ["i64"] * (arity + int(supplied))}}
        return {"native": {"Dict.balance": entry(4), "Set.balance": entry(3)},
                "signatures": "t", "locals": "l", "counters": {"allocations": cost}}

    def test_both_tree_shapes_recycle_the_rotated_children(self):
        verify.controls("TreeRotations", self.rotations(True, 3148), self.rotations(False, 9706))

    def test_receiving_a_token_without_recycling_the_children_fails(self):
        with self.assertRaisesRegex(ValueError, "projected nodes"):
            verify.controls("TreeRotations", self.rotations(True, 5654), self.rotations(False, 9706))

    def test_tree_storage_must_cross_the_actual_call_boundary(self):
        with self.assertRaisesRegex(ValueError, "caller-provided"):
            verify.controls("TreeRotations", self.rotations(False, 3148), self.rotations(False, 9706))

    def test_count_loop_survives_materializing_its_input(self):
        enabled = {"native": {"Ranges.count$loop$10": {}, "Ranges.length$loop$12": {}},
                   "counters": {"allocations": 400061}, "signatures": "t", "locals": "l"}
        disabled = {**enabled, "native": {"List.map": {}, "List.filter": {}, "List.range": {},
                                           "Ranges.length$loop$12": {}},
                    "counters": {"allocations": 450069}}
        verify.controls("Ranges", enabled, disabled)

    def array_layouts(self):
        generic = {"entry": {"name": "loop"}, "imports": ["fai_box_float", "fai_array_set"]}
        functions = {"ArrayLayouts.copy": generic, "ArrayLayouts.through": generic,
                     "ArrayLayouts.countFlags": {"dupCalls": 0},
                     "ArrayLayouts.markFlags": {"dropCalls": 0, "imports": ["fai_drop", "fai_array_set"]}}
        on = {"native": functions, "counters": {"allocations": 1}, "signatures": "t", "locals": "l",
              "objects": dict.fromkeys(functions, "native")}
        return on, {**on, "objects": dict.fromkeys(functions, "ordinary")}

    def test_uniform_bridge_can_still_release_arguments_of_a_flag_loop(self):
        verify.controls("ArrayLayouts", *self.array_layouts())

    def test_flag_read_must_skip_element_acquisition(self):
        on, off = self.array_layouts()
        on["native"]["ArrayLayouts.countFlags"]["dupCalls"] = 1
        with self.assertRaisesRegex(ValueError, "immediate array"):
            verify.controls("ArrayLayouts", on, off)

    def test_flag_store_must_skip_element_release(self):
        on, off = self.array_layouts()
        on["native"]["ArrayLayouts.markFlags"]["dropCalls"] = 1
        with self.assertRaisesRegex(ValueError, "immediate array"):
            verify.controls("ArrayLayouts", on, off)

    def test_flag_store_still_needs_its_shared_fallback(self):
        on, off = self.array_layouts()
        on["native"]["ArrayLayouts.markFlags"]["imports"].remove("fai_array_set")
        with self.assertRaisesRegex(ValueError, "immediate array"):
            verify.controls("ArrayLayouts", on, off)

    def borrowed_slots(self):
        def sample(borrow):
            readers = ["fai_equal_borrowed", "fai_string_length_borrowed"]
            if not borrow:
                readers.append("fai_dup")
            native = {"BorrowedSlots.probe": {"imports": readers, "dupCalls": 0 if borrow else 4},
                      "BorrowedSlots.reader": {"imports": ["fai_make_closure", "fai_dup"],
                                               "dupCalls": 2 if borrow else 4}}
            return {"native": native, "counters": {"allocations": 44}, "signatures": "t", "locals": "l"}
        return sample(True), sample(False)

    def test_compact_fields_acquire_only_owned_results(self):
        verify.controls("BorrowedSlots", *self.borrowed_slots())

    def test_inspecting_compact_fields_cannot_retain_an_extra_owner(self):
        enabled, disabled = self.borrowed_slots()
        enabled["native"]["BorrowedSlots.probe"]["imports"].append("fai_dup")
        with self.assertRaisesRegex(ValueError, "single root owner"):
            verify.controls("BorrowedSlots", enabled, disabled)

    def test_a_control_must_exercise_the_owned_path(self):
        enabled, disabled = self.borrowed_slots()
        disabled["native"]["BorrowedSlots.probe"]["imports"].remove("fai_dup")
        with self.assertRaisesRegex(ValueError, "single root owner"):
            verify.controls("BorrowedSlots", enabled, disabled)

    def test_a_runtime_projection_does_not_prove_a_compact_load(self):
        enabled, disabled = self.borrowed_slots()
        enabled["native"]["BorrowedSlots.probe"]["imports"].append("fai_data_peek")
        with self.assertRaisesRegex(ValueError, "single root owner"):
            verify.controls("BorrowedSlots", enabled, disabled)

    def test_a_skipped_payload_read_does_not_prove_borrowing(self):
        enabled, disabled = self.borrowed_slots()
        enabled["native"]["BorrowedSlots.probe"]["imports"].remove("fai_equal_borrowed")
        with self.assertRaisesRegex(ValueError, "single root owner"):
            verify.controls("BorrowedSlots", enabled, disabled)

    def test_a_closure_cannot_capture_an_unowned_slot(self):
        enabled, disabled = self.borrowed_slots()
        enabled["native"]["BorrowedSlots.reader"]["imports"].remove("fai_dup")
        with self.assertRaisesRegex(ValueError, "escaped closure"):
            verify.controls("BorrowedSlots", enabled, disabled)

    def test_both_fields_escape_through_the_closure(self):
        enabled, disabled = self.borrowed_slots()
        enabled["native"]["BorrowedSlots.reader"]["dupCalls"] = 1
        with self.assertRaisesRegex(ValueError, "escaped closure"):
            verify.controls("BorrowedSlots", enabled, disabled)

    def tree_readers(self):
        def sample(borrow):
            search = {"entry": {"name": "search_ib_n" if borrow else "search_iv_n"},
                      "imports": ["fai_dup"], "dupCalls": 1 if borrow else 4,
                      "dropCalls": 0 if borrow else 9}
            escaping = {"entry": {"name": "escape_iv_v"}, "imports": ["fai_dup"], "dupCalls": 3}
            return {"native": {"TreeReaders.find": search, "TreeReaders.subtree": escaping},
                    "counters": {"allocations": 23}, "signatures": "t", "locals": "l"}
        return sample(True), sample(False)

    def test_only_the_returned_integer_needs_a_reference_in_a_borrowed_search(self):
        verify.controls("TreeReaders", *self.tree_readers())

    def test_a_borrowed_search_cannot_acquire_the_key(self):
        enabled, disabled = self.tree_readers()
        enabled["native"]["TreeReaders.find"]["dupCalls"] += 1
        with self.assertRaisesRegex(ValueError, "borrow its descendants"):
            verify.controls("TreeReaders", enabled, disabled)

    def test_a_borrowed_search_must_acquire_the_returned_integer(self):
        enabled, disabled = self.tree_readers()
        enabled["native"]["TreeReaders.find"]["dupCalls"] = 0
        with self.assertRaisesRegex(ValueError, "borrow its descendants"):
            verify.controls("TreeReaders", enabled, disabled)

    def test_a_miss_cannot_discard_an_unneeded_integer(self):
        enabled, disabled = self.tree_readers()
        enabled["native"]["TreeReaders.find"]["dropCalls"] = 1
        with self.assertRaisesRegex(ValueError, "original word"):
            verify.controls("TreeReaders", enabled, disabled)

    def test_a_hit_cannot_allocate_a_replacement_box(self):
        enabled, disabled = self.tree_readers()
        enabled["native"]["TreeReaders.find"]["imports"].append("fai_box_int")
        with self.assertRaisesRegex(ValueError, "original word"):
            verify.controls("TreeReaders", enabled, disabled)

    def test_the_control_requires_both_child_references(self):
        enabled, disabled = self.tree_readers()
        disabled["native"]["TreeReaders.find"]["dupCalls"] -= 1
        with self.assertRaisesRegex(ValueError, "borrow its descendants"):
            verify.controls("TreeReaders", enabled, disabled)

    def test_a_borrowed_search_must_lend_its_input(self):
        enabled, disabled = self.tree_readers()
        enabled["native"]["TreeReaders.find"]["entry"]["name"] = "search_iv_n"
        with self.assertRaisesRegex(ValueError, "borrow its descendants"):
            verify.controls("TreeReaders", enabled, disabled)

    def test_the_escaping_subtree_still_owns_its_result(self):
        enabled, disabled = self.tree_readers()
        enabled["native"]["TreeReaders.subtree"]["dupCalls"] -= 1
        with self.assertRaisesRegex(ValueError, "escaping subtree"):
            verify.controls("TreeReaders", enabled, disabled)

    def wide_fields(self):
        def sample(reuse):
            main = {"imports": ["fai_make_data_scalar", "fai_apply_n", "fai_box_float"]}
            read = {"entry": {"params": ["i64"] * (2 if reuse else 1)},
                    "imports": ["fai_marshal_float", "fai_reuse" if reuse else "fai_make_data"]}
            return {"native": {"WideFields.main": main, "WideFields.read": read},
                    "counters": {"allocations": 49}, "signatures": "t", "locals": "l"}
        return sample(True), sample(False)

    def test_wide_constructor_crosses_the_bitmap_boundary(self):
        source = (Path(__file__).resolve().parents[2] / "bootstrap/fixtures/qualification/WideFields.fai").read_text()
        declaration, = (line for line in source.splitlines() if line.startswith("  | Packet Float "))
        self.assertEqual(declaration.split()[2:], ["Float", "'a", *(["Unit"] * 61), "Float", "Float", "'a"])
        verify.controls("WideFields", *self.wide_fields())

    def test_wide_first_class_call_must_reach_apply(self):
        fast, slow = self.wide_fields()
        fast["native"]["WideFields.main"]["imports"].remove("fai_apply_n")
        with self.assertRaisesRegex(ValueError, "first-class"):
            verify.controls("WideFields", fast, slow)

    def test_wide_projection_cannot_box_the_raw_field(self):
        fast, slow = self.wide_fields()
        slow["native"]["WideFields.read"]["imports"].append("fai_box_float")
        with self.assertRaisesRegex(ValueError, "reboxing"):
            verify.controls("WideFields", fast, slow)

    def test_wide_result_control_has_no_reuse_slot(self):
        fast, slow = self.wide_fields()
        slow["native"]["WideFields.read"]["entry"]["params"].append("i64")
        with self.assertRaisesRegex(ValueError, "reuse control"):
            verify.controls("WideFields", fast, slow)

    def owned_results(self):
        def entry(width):
            return {"entry": {"returns": ["i64"] * width, "tail": width > 2}}
        sizes = {"words": 8, "choose": 4, "both": 3, "pair": 2}
        enabled = {"native": {f"OwnedReturns.{k}": entry(n) for k, n in sizes.items()},
                   "counters": {"allocations": 30}, "signatures": "t", "locals": "l"}
        disabled = {**enabled, "native": {key: entry(1) for key in enabled["native"]},
                    "counters": {"allocations": 200030}}
        return enabled, disabled

    def test_direct_owned_group_and_boxed_control(self):
        verify.controls("OwnedReturns", *self.owned_results())

    def test_private_register_group_must_use_the_private_convention(self):
        enabled, disabled = self.owned_results()
        enabled["native"]["OwnedReturns.words"]["entry"]["tail"] = False
        with self.assertRaisesRegex(ValueError, "OwnedReturns.words"):
            verify.controls("OwnedReturns", enabled, disabled)

    def test_unboxed_signature_alone_cannot_prove_payload_elimination(self):
        enabled, disabled = self.owned_results()
        disabled["counters"]["allocations"] = 100030
        with self.assertRaisesRegex(ValueError, "allocation savings"):
            verify.controls("OwnedReturns", enabled, disabled)

    def reading_results(self):
        def sample(width):
            name = f"reader{width}"
            source = "ParameterizedResults.Source."
            native = {source + "read": {"entry": {"name": name, "returns": ["i64"] * width}},
                      source + "select": {"entry": {"name": "select", "returns": ["i64"] * width}},
                      "ParameterizedResults.indexed": {"imports": ["select"]},
                      source + "mapSplit": {"entry": {"returns": ["i64"] * (3 if width == 2 else 1)}},
                      source + "send": {"entry": {"returns": ["i64"]}},
                      source + "choose": {"entry": {"returns": ["i64"]}},
                      "ParameterizedResults.sum": {"imports": [name]}}
            if width == 1:
                native.update({"Result.map": {}, "Result.mapError": {}})
            return {"native": native, "counters": {"allocations": 4100 if width == 1 else 3},
                    "signatures": "t", "locals": "l"}
        return sample(2), sample(1)

    def test_concrete_application_removes_outer_result(self):
        verify.controls("ParameterizedResults", *self.reading_results())

    def test_mapped_results_must_reach_the_selected_branch(self):
        enabled, disabled = self.reading_results()
        enabled["native"]["Result.mapError"] = {}
        with self.assertRaisesRegex(ValueError, "compatible maps"):
            verify.controls("ParameterizedResults", enabled, disabled)

    def test_an_old_caller_cannot_consume_the_new_result(self):
        enabled, disabled = self.reading_results()
        enabled["native"]["ParameterizedResults.sum"]["imports"] = ["reader1"]
        with self.assertRaisesRegex(ValueError, "caller"):
            verify.controls("ParameterizedResults", enabled, disabled)

    def test_recursive_index_must_lose_only_the_outer_result(self):
        enabled, disabled = self.reading_results()
        enabled["native"]["ParameterizedResults.Source.select"]["entry"]["returns"].pop()
        with self.assertRaisesRegex(ValueError, "recursive index"):
            verify.controls("ParameterizedResults", enabled, disabled)

    def test_a_stored_function_prevents_payload_transfer(self):
        enabled, disabled = self.reading_results()
        enabled["native"]["ParameterizedResults.Source.choose"]["entry"]["returns"].append("i64")
        with self.assertRaisesRegex(ValueError, "choose"):
            verify.controls("ParameterizedResults", enabled, disabled)

    def test_a_mapped_branch_cannot_drop_a_word_of_the_other_payload(self):
        enabled, disabled = self.reading_results()
        enabled["native"]["ParameterizedResults.Source.mapSplit"]["entry"]["returns"].pop()
        with self.assertRaisesRegex(ValueError, "split error"):
            verify.controls("ParameterizedResults", enabled, disabled)

    def test_reconstructing_the_result_after_every_read_does_not_qualify(self):
        enabled, disabled = self.reading_results()
        enabled["counters"]["allocations"] += 1
        with self.assertRaisesRegex(ValueError, "outer Result"):
            verify.controls("ParameterizedResults", enabled, disabled)

    def test_private_edit_must_change_its_emitted_caller(self):
        baseline = {"output": {"signatures": "t", "objects": {"M.f": {"object": "original"}},
                               "executable": "before"}}
        control = deepcopy(baseline)
        control["output"]["executable"] = "after"
        control["output"]["objects"]["M.f"]["object"] = "updated"
        with self.assertRaisesRegex(ValueError, "unexpected changed objects"):
            verify.changed_definition(baseline, control, "M.other")

    def test_diagnostic_control_selects_the_written_module_name_once(self):
        path = Path(__file__).resolve().parents[2] / "compiler/src/types/FunctionalQueries.fai"
        source = path.read_bytes()
        old, new = verify.MISSING_EDIT
        self.assertEqual(source.count(old), 1)
        self.assertNotIn(new, source)
        edited = source.replace(old, new)
        self.assertIn(b'missing "FAI2008" ("no module named `" ++ id.scope', edited)
        self.assertIn(new, edited.split(b"let qualifiedIssue ", 1)[1].split(b"\nlocated :", 1)[0])
