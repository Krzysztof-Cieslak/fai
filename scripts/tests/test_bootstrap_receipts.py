"""Recompute archived measurements, including receipts for failed comparisons."""

import hashlib
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cli_cases as clients
import bootstrap_observations as obs
import bootstrap_rebuild as rebuild
import bootstrap_receipts as receipts


class OutcomeTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.log = self.folder / "stdout"
        self.log.write_text("test alpha ... ok\ntest beta ... FAILED\n")
        self.expected = {"alpha": True, "beta": False}

    def test_a_disagreement_preserves_the_original_failure(self):
        receipts.outcomes(self.folder, self.expected)

    def test_duplicated_success_cannot_replace_another_case(self):
        self.log.write_text("test alpha ... ok\ntest alpha ... ok\n")
        with self.assertRaisesRegex(obs.Difference, "identities"):
            receipts.outcomes(self.folder, self.expected)

    def test_disagreement_cannot_be_summarized_as_a_match(self):
        with self.assertRaisesRegex(obs.Difference, "outcomes"):
            receipts.outcomes(self.folder, {"alpha": True, "beta": True})

    def test_an_ignored_case_does_not_qualify(self):
        self.log.write_text("test alpha ... ok\ntest beta ... ignored\n")
        with self.assertRaisesRegex(obs.Difference, "identities"):
            receipts.outcomes(self.folder, self.expected)


class InventoryTests(unittest.TestCase):
    def test_different_targets_may_have_the_same_leaf_name(self):
        receipts.independent_tests({"fai-core::map"}, ["fai-tests::array::map"], ["fai-cli::run::map"])

    def test_an_object_inspection_cannot_also_count_as_an_image_invocation(self):
        case = "fai-tests::consume_fields::a_complete_pair_can_transfer"
        with self.assertRaisesRegex(ValueError, "duplicate object reader"):
            receipts.independent_tests(set(), [case], [], [case])

    def test_a_direct_image_test_cannot_also_count_as_an_edit_test(self):
        case = "fai-tests::ordered_arrays::edit"
        with self.assertRaisesRegex(ValueError, "duplicate retained image"):
            receipts.independent_tests({case}, [case], [])

    def test_a_native_client_test_cannot_also_count_as_a_direct_image_test(self):
        case = "fai-tests::native::build"
        with self.assertRaisesRegex(ValueError, "duplicate installed client"):
            receipts.independent_tests(set(), [case], [case])

    def test_a_client_test_cannot_also_count_as_a_compiler_case(self):
        case = "fai-tests::cli::check"
        with self.assertRaisesRegex(ValueError, "duplicate installed client"):
            receipts.independent_tests({case}, [], [case])


class NativeTests(unittest.TestCase):
    def setUp(self):
        self.case = {"kind": "execute", "files": [["M.fai", "module M"]], "focus": "M.fai",
                     "name": "main", "expected": [0, "ok", 4, 1, 0]}
        self.measured = {"evidence": {"execution": [0, "ok", 2, 0, 0]}}

    def test_use_measured_counters_even_when_the_reference_allocated_more(self):
        answer = receipts.native_answers([self.case], [self.measured], False)
        self.assertEqual(answer, {"module M": [0, "ok", 2, 0, 0]})

    def test_negative_counts_cannot_be_replayed(self):
        self.measured["evidence"]["execution"][2] = -1
        with self.assertRaisesRegex(ValueError, "allocation"):
            receipts.native_answers([self.case], [self.measured], False)

    def test_source_order_and_instruction_options_survive_the_archive(self):
        case = {**self.case, "kind": "instructions", "expected": [{}, True, False]}
        ir = ["function entry", "function wrapper"]
        observed = {"evidence": {"ir": ir}}
        self.assertEqual(receipts.native_answers([case], [observed], True),
                         {"source": "module M", "name": "main", "shadow": True,
                          "concurrent": False, "ir": ir})

    def test_an_occurrence_cannot_disagree_with_the_previous_observation(self):
        second = {"evidence": {"execution": [0, "ok", 7, 0, 0]}}
        with self.assertRaisesRegex(obs.Difference, "repeated execution"):
            receipts.native_answers([self.case] * 2, [self.measured, second], False)


class InstalledTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.folder = self.root / "fai-tests-native"
        self.folder.mkdir()
        log = self.folder / "000.txt"
        log.write_bytes(b"test stable ... ok\n" + clients.MARKER +
                        b"\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n")
        names = ["fai-tests::native::stable"]
        (self.root / "clients.txt").write_text(names[0] + "\n")
        self.inputs = {"inventory": rebuild.compiler.file_digest(self.root / "clients.txt")}
        manifest = {"sources": "source"}
        identity = hashlib.sha256(rebuild.canonical(manifest) + b"\n").hexdigest()
        self.results = {"stable": {"log": "000.txt", "status": 0, "passed": True, "receipts": 1,
                                   "sha256": rebuild.compiler.file_digest(log)}}
        self.summary = {"manifest": manifest, "compiler": {"sourceId": "source", "toolBuildId": identity},
                        "cases": rebuild.digest(names), "count": 1}

    def verify(self):
        rebuild.write(self.folder / "cases.json", self.results)
        proof = {"results": rebuild.digest(self.results), "count": len(self.results)}
        receipts.installed(self.root, {**self.summary, "binaries": {"fai-tests::native": proof}}, self.inputs)

    def test_relocated_client_logs(self):
        self.verify()

    def test_another_installation_is_rejected(self):
        self.summary["compiler"]["toolBuildId"] = "other"
        with self.assertRaisesRegex(ValueError, "tool identity"):
            self.verify()

    def test_a_modified_case_log_is_rejected(self):
        (self.folder / "000.txt").write_bytes(b"test stable ... ok\n")
        with self.assertRaisesRegex(ValueError, "unverified client case"):
            self.verify()

    def test_a_missing_invocation_receipt_is_rejected(self):
        self.results["stable"]["receipts"] = 0
        with self.assertRaisesRegex(ValueError, "unverified client case"):
            self.verify()

    def test_a_log_outside_its_test_directory_is_rejected(self):
        self.results["stable"]["log"] = "../000.txt"
        with self.assertRaisesRegex(ValueError, "unexpected integration"):
            self.verify()
