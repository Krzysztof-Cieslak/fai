"""Validate heap accounting, per-function image identity and control assertions."""

from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cases as cases
import bootstrap_history as history
import bootstrap_observations as observations
import bootstrap_rebuild as rebuild
import bootstrap_space as space


class SpaceTests(unittest.TestCase):
    def setUp(self):
        self.data = {"input": 4096, "result": 42, "peakObjects": 1, "peakBytes": 24, "allocations": 1,
                     "arrayCopies": 0, "peakBacking": 65536, "slabs": 65536, "mapped": 0, "system": 0}
        self.case = {"kind": "liveSpace", "expected": [4096, 42, None]}

    def test_live_accounting_preserves_the_input_and_result(self):
        self.assertEqual(space.project(self.case, self.data),
                         [4096, 42, {"peak_objects": 1, "peak_bytes": 24, "allocations": 1, "array_copies": 0}])

    def test_storage_accounting_separates_retention_domains(self):
        self.case["kind"] = "backingSpace"
        self.assertEqual(space.project(self.case, self.data), [4096, 42, 24, 65536, [65536, 0, 0]])

    def test_another_iteration_count_cannot_supply_the_answer(self):
        self.data["input"] = 8
        with self.assertRaisesRegex(observations.Difference, "input and result"):
            space.project(self.case, self.data)

    def test_incorrect_answer_fails_even_if_storage_was_constant(self):
        self.data["result"] = 43
        with self.assertRaisesRegex(observations.Difference, "input and result"):
            space.project(self.case, self.data)

    def test_retaining_a_mapping_fails(self):
        self.data["mapped"] = 32768
        with self.assertRaisesRegex(ValueError, "unreleased"):
            space.project(self.case, self.data)

    def test_a_retained_slab_cannot_exceed_the_peak(self):
        self.data["peakBacking"] = 0
        with self.assertRaisesRegex(ValueError, "unreleased"):
            space.project(self.case, self.data)

    def test_negative_live_bytes_fail(self):
        self.data["peakBytes"] = -1
        with self.assertRaisesRegex(ValueError, "allocation observations"):
            space.project(self.case, self.data)

    def test_boolean_is_not_an_allocation_count(self):
        self.data["allocations"] = True
        with self.assertRaisesRegex(ValueError, "allocation observations"):
            space.project(self.case, self.data)


class ChunkControlTests(unittest.TestCase):
    def setUp(self):
        self.cells = {"peak_objects": 7, "peak_bytes": 168, "allocations": 7, "array_copies": 0}
        self.inputs = [{"name": "chunks", "kind": "liveSpace", "expected": [n, n * 10, self.cells]}
                       for n in (8, 4096)]
        self.control = {"observations": [{"evidence": {"answer": deepcopy(c["expected"])}} for c in self.inputs]}
        self.default = deepcopy(self.control)
        self.default["queryAssertions"] = False
        for case in self.default["observations"]:
            case["evidence"]["answer"][2] = dict.fromkeys(self.cells, 0)

    def verify(self):
        space.chunk_control(self.inputs, self.default, self.control)

    def test_seven_nonempty_cells_become_permanent(self):
        self.verify()

    def test_a_fresh_allocation_in_the_long_run_fails(self):
        self.default["observations"][1]["evidence"]["answer"][2]["allocations"] = 1
        with self.assertRaisesRegex(observations.Difference, "permanent chunks"):
            self.verify()

    def test_cannot_substitute_a_different_output_for_a_zero_peak(self):
        self.default["observations"][0]["evidence"]["answer"][1] = 0
        with self.assertRaisesRegex(observations.Difference, "chunk fold output"):
            self.verify()

    def test_the_control_requires_the_reference_allocation_pattern(self):
        self.control["observations"][1]["evidence"]["answer"][2]["peak_objects"] = 8
        with self.assertRaisesRegex(observations.Difference, "dynamic chunks"):
            self.verify()

    def test_a_control_cannot_report_the_default_case_as_passing(self):
        self.default["queryAssertions"] = True
        with self.assertRaisesRegex(ValueError, "default chunk"):
            self.verify()


class ImageTests(unittest.TestCase):
    def setUp(self):
        self.name = "M.step"
        unit = {"settings": {"pic": False},
                "data": [{"name": space.symbol(self.name), "export": True, "writable": False}]}
        self.group = {"ok": True, "units": ["$launcher", self.name],
                      "image": {"version": 1, "arguments": [], "libraries": [], "concurrent": False,
                                "units": [{}, unit]}}
        self.definition = {"bindings": {self.name: {"type": "Int -> Int"}}, "batch": deepcopy(unit)}
        self.definition["batch"]["settings"]["pic"] = True

    def check(self):
        space.select(self.group, self.name, self.definition)

    def test_compare_without_changing_either_relocation_mode(self):
        original = deepcopy(self.group), deepcopy(self.definition)
        self.check()
        self.assertEqual((self.group, self.definition), original)

    def test_wrong_closure_name(self):
        for unit in (self.group["image"]["units"][1], self.definition["batch"]):
            unit["data"][0]["name"] = space.symbol("Other.step")
        with self.assertRaisesRegex(ValueError, "uniform closure"):
            self.check()

    def test_foreign_libraries_are_not_loaded(self):
        self.group["image"]["libraries"] = ["/external"]
        with self.assertRaisesRegex(ValueError, "measurement image"):
            self.check()

    def test_stale_instructions_cannot_qualify(self):
        self.group["image"]["units"][1]["operations"] = ["stale"]
        with self.assertRaisesRegex(observations.Difference, "instruction batch"):
            self.check()

    def test_the_source_must_have_a_unary_integer_signature(self):
        self.definition["bindings"][self.name]["type"] = "Int -> Float"
        with self.assertRaisesRegex(observations.Difference, "measurement type"):
            self.check()


class ControlTests(unittest.TestCase):
    def setUp(self):
        self.name = "tests::record_update_copies_a_shared_record"
        self.inputs = [{"kind": "execute", "expected": [0, answer, cost, 0, 0]}
                       for answer, cost in (("11\n", 10), ("21\n", 11))]
        self.corpus = {"fai-codegen": {self.name: self.inputs}}
        def trial(passed):
            rows = []
            for i, case in enumerate(self.inputs):
                value = [*case["expected"][:2], 10 + (i if passed else 0), 0, 0]
                rows.append({"input": rebuild.digest(case), "kind": case["kind"], "assertions": {"aot": 1},
                             "evidence": {"execution": value}})
            return {"status": "observed" if passed else "different", "originalAssertions": passed,
                    "observations": rows}
        self.base, self.control = trial(False), trial(True)
        self.base["controls"] = {"no-static": self.control}
        self.results = {"fai-codegen": {self.name: self.base}}

    def test_a_passing_control_does_not_replace_the_default_disagreement(self):
        index = cases.inventory(self.corpus, self.results)
        self.assertEqual(index["fai-codegen::" + self.name],
                         ("different", "control:no-static,execute*2,rust-assertions!counters"))

    def test_summary_counts_the_control_separately_from_the_original_failure(self):
        summary = cases.counts(self.results)
        self.assertEqual(summary["executionAssertions"], {"different": 1})
        self.assertEqual(summary["originalAssertions"], 0)
        self.assertEqual(summary["controls"], {"no-static": 1})

    def test_multiple_measurements_still_replay_one_original_test(self):
        item = {"kind": "liveSpace", "assertions": {"liveSpace": 1}}
        test = {"observations": [item, item], "status": "observed", "queryAssertions": True}
        summary = cases.counts({"fai-tests::perceus_space": {"case": test}})
        self.assertEqual(summary["queryFamilies"], {"storage": {"passed": 1}})
        self.assertEqual(summary["observations"], {"liveSpace": 2})

    def test_control_must_reach_original_assertion(self):
        self.control["originalAssertions"] = False
        with self.assertRaisesRegex(ValueError, "successful no-static"):
            cases.inventory(self.corpus, self.results)

    def test_control_cannot_hide_a_different_cost(self):
        self.control["observations"][1]["evidence"]["execution"][2] += 1
        with self.assertRaisesRegex(ValueError, "record cost"):
            cases.inventory(self.corpus, self.results)

    def test_control_requires_the_same_source(self):
        self.control["observations"][1]["input"] = "another"
        with self.assertRaisesRegex(observations.Difference, self.name):
            cases.inventory(self.corpus, self.results)

    def test_unrelated_controls_do_not_count(self):
        self.base["controls"]["no-borrow"] = self.control
        with self.assertRaisesRegex(observations.Difference, "control modes"):
            cases.inventory(self.corpus, self.results)

    def test_a_different_answer_cannot_supply_an_allocation_delta(self):
        self.control["observations"][1]["evidence"]["execution"][1] = "11\n"
        with self.assertRaisesRegex(observations.Difference, "record outputs"):
            cases.inventory(self.corpus, self.results)

    def test_a_missing_incremental_case_fails_the_selection(self):
        with self.assertRaisesRegex(ValueError, "missing"):
            history.selected("fai-tests::syntax_nesting", ["other"])

    def test_select_only_reviewed_incremental_cases_in_a_mixed_binary(self):
        name = "nesting_edits_match_clean_diagnostics"
        self.assertEqual(history.selected("fai-tests::syntax_nesting", ["other", name]), [name])
