"""The intended assertion has to fail twice and recover on the exact same inputs."""

from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_sensitivity as sensitivity


class InventoryTests(unittest.TestCase):
    def setUp(self):
        self.path = Path(self.enterContext(tempfile.TemporaryDirectory())) / "inventory.tsv"
        self.header = "Fai module\tKind\tCase\n"
        self.row = "TypeTests\ttest\tinference\n"

    def test_a_changed_header_cannot_silently_drop_the_first_test(self):
        self.path.write_text(self.row)
        with self.assertRaisesRegex(ValueError, "invalid test inventory"):
            sensitivity.inventory(self.path)

    def test_the_inventory_cannot_count_one_test_twice(self):
        self.path.write_text(self.header + self.row + self.row)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            sensitivity.inventory(self.path)

    def test_inventory_order_stays_canonical(self):
        self.path.write_text(self.header + self.row + self.row.replace("TypeTests", "CoreTests"))
        with self.assertRaisesRegex(ValueError, "unordered"):
            sensitivity.inventory(self.path)

    def test_a_test_and_property_cannot_share_an_identity(self):
        self.path.write_text(self.header + self.row + self.row.replace("test", "property"))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            sensitivity.inventory(self.path)

    def test_unknown_case_kinds_are_rejected(self):
        self.path.write_text(self.header + self.row.replace("test", "example"))
        with self.assertRaisesRegex(ValueError, "invalid Fai case"):
            sensitivity.inventory(self.path)


class EditSiteTests(unittest.TestCase):
    def test_multibyte_source_is_retained(self):
        self.assertEqual(sensitivity.change("// λ\nold".encode(), "old", "new"), "// λ\nnew".encode())

    def test_missing_edit(self):
        with self.assertRaisesRegex(ValueError, "one site"):
            sensitivity.change(b"another expression", "old", "new")

    def test_ambiguous_edit(self):
        with self.assertRaisesRegex(ValueError, "one site"):
            sensitivity.change(b"old + old", "old", "new")

    def test_unchanged_edit(self):
        with self.assertRaisesRegex(ValueError, "one site"):
            sensitivity.change(b"old", "old", "old")


class SelectionTests(unittest.TestCase):
    def setUp(self):
        self.root = sensitivity.compiler.ROOT
        self.key = ("LocalityTests", "a loop input may be from an earlier iteration")
        self.sites = {self.key: {"line": 1, "kind": "test"}}
        self.required = {self.key: "test"}
        self.fault = {"module": "Locality", "before": "if Set.member label ctx.loops then",
                      "after": "if false then", "fault": "ignore previous iterations",
                      "tests": {self.key[0]: [self.key[1]]}}

    def test_reviewed_faults_cover_each_selected_case(self):
        selected = sensitivity.catalogue(self.root)
        self.assertTrue(selected)
        self.assertEqual({(item["module"], item["title"]): item["kind"] for item in selected},
                         sensitivity.inventory(self.root / "bootstrap/fault-cases.tsv"))

    def test_selection_records_the_actual_edit(self):
        [item] = sensitivity.probes(self.root, [self.fault], self.required, self.sites)
        self.assertEqual(item["kind"], "test")
        self.assertEqual(item["edit"]["path"], "src/ownership/Locality.fai")
        self.assertNotEqual(item["edit"]["changed"], item["edit"]["original"])

    def test_case_without_a_fault(self):
        with self.assertRaisesRegex(ValueError, "missing probes"):
            sensitivity.probes(self.root, [], self.required, self.sites)

    def test_duplicate_fault_for_one_case(self):
        with self.assertRaisesRegex(ValueError, "repeated probe"):
            sensitivity.probes(self.root, [self.fault, self.fault], self.required, self.sites)

    def test_property_requires_a_generated_case(self):
        self.required[self.key] = "property"
        with self.assertRaisesRegex(ValueError, "expected property"):
            sensitivity.probes(self.root, [self.fault], self.required, self.sites)

    def test_probe_must_be_reviewed_independently(self):
        with self.assertRaisesRegex(ValueError, "unreviewed"):
            sensitivity.probes(self.root, [self.fault], {}, self.sites)

    def test_an_edit_cannot_modify_a_test(self):
        self.fault["module"] = "LocalityTests"
        with self.assertRaisesRegex(ValueError, "implementation edit"):
            sensitivity.probes(self.root, [self.fault], self.required, self.sites)


class FilteredTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.tests = self.root / "compiler/tests"
        self.tests.mkdir(parents=True)
        (self.tests / "Selected.fai").write_text('module Selected\n  Test.test "one" body\n')

    def filtered(self):
        group, count = sensitivity.test_inputs(self.root, [{"module": "Selected"}])["Selected"]
        self.assertIn(self.tests / "Selected.fai", group)
        return count

    def test_a_single_case_has_no_filtered_siblings(self):
        self.assertEqual(self.filtered(), 0)

    def test_compiler_dependencies_contribute_inline_contracts(self):
        vendor = self.root / "compiler/src/vendor/lib"
        vendor.mkdir(parents=True)
        (vendor / "Library.fai").write_text('module Library\n// λ\nexample: true\nforall a: a = a\n')
        self.assertEqual(self.filtered(), 2)

    def test_only_the_selected_suites_and_their_helpers_contribute(self):
        (self.tests / "Selected.fai").write_text('module Selected\n  Test.test "one" Helpers.body\n')
        (self.tests / "Helpers.fai").write_text('module Helpers\n  Test.property "two" gen law\nexample: true\n')
        (self.tests / "Other.fai").write_text('module Other\n  Test.test "three" body\nexample: true\n')
        self.assertEqual(self.filtered(), 2)


class LocationTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        path = self.root / "compiler/tests/LawTests.fai"
        path.parent.mkdir(parents=True)
        raw = ('module LawTests\nlet law x = Expect.isTrue "λ" x\nlet tests = Test.describe "laws" [\n'
               '  Test.property "works" arbitrary law\n]\n').encode()
        path.write_bytes(raw)
        self.table = {}
        for key, name in (("law:4", b"Expect.isTrue"), ("tests:0", b"Test.describe"), ("tests:2", b"Test.property")):
            start = raw.index(name)
            self.table["LawTests." + key] = ["tests/LawTests.fai", [start, start + len(name)]]
        self.probe = {"line": 4, "kind": "property"}
        self.issue = {"source": "LawTests.law:4", "expected": "true", "actual": "false"}
        self.result = {"source": "LawTests.tests:2", "path": "tests/LawTests.fai", "span": [raw.index(b"let tests"), len(raw)],
                       "failures": [self.issue]}

    def resolve(self):
        sites = sensitivity.locations(self.root, self.table)
        return sensitivity.assertion_sites(self.probe, {"changed": {"result": self.result}}, sites)

    def test_actual_test_and_helper_lines(self):
        report = self.resolve()
        self.assertEqual(report["test"]["line"], 4)
        self.assertEqual(report["assertions"][0]["line"], 2)

    def test_missing_declaration(self):
        del self.table["LawTests.tests:2"]
        with self.assertRaisesRegex(ValueError, "missing test locations"):
            self.resolve()

    def test_location_from_another_module(self):
        self.table["LawTests.law:4"][0] = "src/LawTests.fai"
        with self.assertRaisesRegex(ValueError, "outside its module"):
            self.resolve()

    def test_duplicated_site(self):
        self.table["LawTests.other:3"] = self.table["LawTests.law:4"]
        with self.assertRaisesRegex(ValueError, "duplicate test location"):
            self.resolve()

    def test_wrong_constructor(self):
        self.probe["kind"] = "test"
        with self.assertRaisesRegex(ValueError, "different test site"):
            self.resolve()

    def test_location_from_another_helper(self):
        self.table["LawTests.unrelated:4"] = self.table.pop("LawTests.law:4")
        with self.assertRaisesRegex(ValueError, "another test binding"):
            self.resolve()

    def test_missing_assertion_site(self):
        del self.table["LawTests.law:4"]
        with self.assertRaisesRegex(ValueError, "missing assertion site"):
            self.resolve()

    def test_unknown_test_site(self):
        self.result["source"] = "LawTests.tests:982"
        with self.assertRaisesRegex(ValueError, "missing test site"):
            self.resolve()

    def test_wrong_assertion_text(self):
        self.issue["actual"] = "unrelated"
        with self.assertRaisesRegex(ValueError, "does not match"):
            self.resolve()

    def test_bad_byte_offset_after_unicode(self):
        self.table["LawTests.tests:2"][1][0] -= 1
        with self.assertRaisesRegex(ValueError, "unexpected test operation"):
            self.resolve()

    def test_suite_span_omits_its_case(self):
        self.result["span"][1] = self.table["LawTests.tests:2"][1][0]
        with self.assertRaisesRegex(ValueError, "different test site"):
            self.resolve()


class ObservationTests(unittest.TestCase):
    def setUp(self):
        self.probe = {"module": "SolverTests", "title": "sharing", "kind": "property",
                      "edit": {"original": "base", "changed": "fault"}}
        event = {
            "suite": "SolverTests", "source": "SolverTests.tests:10", "subject": "SolverTests.tests",
            "name": "sharing", "path": "tests/SolverTests.fai", "names": ["λ", "sharing"],
            "kind": "case", "span": [1, 50], "ordinal": 0, "termination": None,
            "symbol": None, "binders": [],
            "code": "", "status": "passed", "id": "1:λ7:sharing", "identity": "1:λ7:sharing",
            "stdout": "", "failures": [], "message": "",
        }
        base = {"source": "base", "result": event, "options": [42, 128, 100], "filtered": 1,
                "focused": False, "work": {"inference": 1, "executions": 10, "evictions": 0,
                                           "edges": 0, "retained": 100},
                "semantics": "a" * 64, "discovery": {"SolverTests.tests": 5}}
        failure = {"kind": "assertion", "context": ["counterexample: 3", "seed: 42; trials: 128; max size: 100"],
                   "source": "SolverTests.sharing:2", "message": "inconsistent", "expected": "true", "actual": "false"}
        changed = deepcopy(base)
        changed.update(source="fault", semantics="b" * 64)
        changed["result"].update(code="FAI6009", status="failed", failures=[failure],
                                 message="assertion: inconsistent\nexpected: true\nactual: false\n"
                                         "counterexample: 3\nseed: 42; trials: 128; max size: 100")
        self.history = {"original": base, "changed": changed, "repeated": deepcopy(changed), "restored": deepcopy(base)}
        self.history["repeated"]["work"].update(inference=0, executions=0)

    def verify(self):
        sensitivity.verify(self.probe, self.history, 1)

    def test_distinct_fault_and_repair(self):
        self.verify()

    def test_missing_repair(self):
        del self.history["restored"]
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.verify()

    def test_mismatched_repair(self):
        self.history["restored"]["source"] = "other"
        with self.assertRaisesRegex(ValueError, "source"):
            self.verify()

    def test_repaired_answer_changed(self):
        self.history["restored"]["semantics"] = "c" * 64
        with self.assertRaisesRegex(ValueError, "repair"):
            self.verify()

    def test_worker_interruption_is_not_an_assertion(self):
        self.history["changed"]["result"]["termination"] = "crash"
        with self.assertRaisesRegex(ValueError, "interruption"):
            self.verify()

    def test_missing_counterexample(self):
        self.history["changed"]["result"]["failures"][0]["context"].pop(0)
        with self.assertRaisesRegex(ValueError, "witness"):
            self.verify()

    def test_empty_counterexample(self):
        self.history["changed"]["result"]["failures"][0]["context"][0] = "counterexample: "
        with self.assertRaisesRegex(ValueError, "witness"):
            self.verify()

    def test_operation_failure(self):
        self.history["changed"]["result"]["failures"][0]["kind"] = "operation"
        with self.assertRaisesRegex(ValueError, "assertion failure"):
            self.verify()

    def test_pass_despite_fault(self):
        self.history["changed"]["result"] = self.history["original"]["result"]
        with self.assertRaisesRegex(ValueError, "assertion failure"):
            self.verify()

    def test_different_failure_on_repetition(self):
        self.history["repeated"]["result"]["failures"][0]["source"] = "SolverTests.another:5"
        with self.assertRaisesRegex(ValueError, "replay"):
            self.verify()

    def test_message_must_describe_the_actual_failure(self):
        self.history["changed"]["result"]["failures"][0]["actual"] = "different"
        with self.assertRaisesRegex(ValueError, "failure text"):
            self.verify()

    def test_missing_failure_location(self):
        self.history["changed"]["result"]["failures"][0]["source"] = ""
        with self.assertRaisesRegex(ValueError, "missing structured assertion"):
            self.verify()

    def test_other_case_with_the_same_leaf_name(self):
        for stage in ("changed", "repeated"):
            event = self.history[stage]["result"]
            event.update(id="1:z7:sharing", identity="1:z7:sharing", names=["z", "sharing"])
        with self.assertRaisesRegex(ValueError, "different declaration"):
            self.verify()

    def test_other_suite(self):
        self.history["changed"]["result"]["suite"] = "AnotherTests"
        with self.assertRaisesRegex(ValueError, "wrong test"):
            self.verify()

    def test_focused_run(self):
        self.history["original"]["focused"] = True
        with self.assertRaisesRegex(ValueError, "selection"):
            self.verify()

    def test_filtered_count_must_match_the_inputs_even_when_all_stages_agree(self):
        for item in self.history.values():
            item["filtered"] += 1
        with self.assertRaisesRegex(ValueError, "selection"):
            self.verify()

    def test_trials_reduced(self):
        self.history["repeated"]["options"][1] = 1
        with self.assertRaisesRegex(ValueError, "generator"):
            self.verify()

    def test_stale_inference_after_repair(self):
        self.history["restored"]["work"]["inference"] = 0
        with self.assertRaisesRegex(ValueError, "inference"):
            self.verify()

    def test_cold_repetition(self):
        self.history["repeated"]["work"]["executions"] = 10
        with self.assertRaisesRegex(ValueError, "recomputed"):
            self.verify()

    def test_repeated_query_walk(self):
        self.history["repeated"]["work"]["edges"] = 1
        with self.assertRaisesRegex(ValueError, "recomputed"):
            self.verify()

    def test_negative_query_work(self):
        self.history["changed"]["work"]["edges"] = -1
        with self.assertRaisesRegex(ValueError, "invalid query"):
            self.verify()

    def test_warm_query_count_changed(self):
        self.history["repeated"]["work"]["retained"] += 1
        with self.assertRaisesRegex(ValueError, "warm query count"):
            self.verify()

    def test_omitted_discovery(self):
        self.history["changed"]["discovery"] = {}
        with self.assertRaisesRegex(ValueError, "missing compiler observations"):
            self.verify()

    def test_eviction(self):
        self.history["changed"]["work"]["evictions"] = 1
        with self.assertRaisesRegex(ValueError, "evicting"):
            self.verify()

    def test_retention_limit(self):
        self.history["changed"]["work"]["retained"] = 196_609
        with self.assertRaisesRegex(ValueError, "evicting"):
            self.verify()
