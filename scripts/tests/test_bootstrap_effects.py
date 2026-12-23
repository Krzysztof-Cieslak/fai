"""The callback comparison requires every inferred signature and the complete error sequence."""

from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_effects as effects


class Applications(unittest.TestCase):
    def setUp(self):
        self.path = Path("run/Callbacks.fai")
        self.spans = {"case00": (10, 40), "case01": (41, 98)}
        self.source = "Callbacks.case00"
        self.signature = "Ticket 'e -> () / 'e"
        self.symbols = {"schemaVersion": 1, "symbols": [
            {"name": "case00", "path": self.source, "signature": self.signature}
        ], "truncated": False}
        self.reference = {"schemaVersion": 1, "ok": False, "diagnostics": [
            {"code": "FAI3001", "message": text, "severity": "error",
             "primary": {"file": self.path.name, "byteStart": 55, "byteEnd": 95}}
            for text in ("first", "second")
        ]}
        self.candidate = {"schemaVersion": 1, "ok": False, "module": "Callbacks", "warnings": [],
                          "bindings": {self.source: {"type": self.signature}}, "diagnostics": [
                              {"path": str(self.path), "code": "FAI3001", "span": [55, 95], "message": text}
                              for text in ("first", "second")
                          ]}

    def compare(self):
        return effects.compare(self.spans, self.path, self.reference, self.symbols, self.candidate)

    def test_multiple_diagnostics_on_one_application(self):
        self.assertEqual(self.compare(), {"case00": self.signature, "case01": [
            ["FAI3001", 55, 95, "first"], ["FAI3001", 55, 95, "second"]
        ]})

    def test_failing_batch_still_checks_accepted_siblings(self):
        self.candidate["bindings"][self.source]["type"] = "Ticket {} -> ()"
        with self.assertRaisesRegex(ValueError, "case00"):
            self.compare()

    def test_both_implementations_omit_the_same_binding(self):
        self.candidate["bindings"].clear()
        self.symbols["symbols"].clear()
        with self.assertRaisesRegex(ValueError, "case00"):
            self.compare()

    def test_duplicate_symbol_cannot_replace_an_earlier_result(self):
        self.symbols["symbols"] *= 2
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            self.compare()

    def test_truncation_with_all_expected_names_is_still_incomplete(self):
        self.symbols["truncated"] = True
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.compare()

    def test_earlier_revision_of_another_document(self):
        self.candidate["diagnostics"][0]["path"] = "earlier/Callbacks.fai"
        with self.assertRaisesRegex(ValueError, "another input"):
            self.compare()

    def test_missing_error_on_the_second_argument(self):
        self.candidate["diagnostics"].pop()
        with self.assertRaisesRegex(ValueError, "diagnostics differ"):
            self.compare()

    def test_diagnostics_in_the_opposite_order(self):
        self.candidate["diagnostics"].reverse()
        with self.assertRaisesRegex(ValueError, "diagnostics differ"):
            self.compare()

    def test_wrong_byte_range(self):
        self.candidate["diagnostics"][0]["span"][1] += 1
        with self.assertRaisesRegex(ValueError, "diagnostics differ"):
            self.compare()

    def test_header_failure_cannot_count_as_a_rejected_case(self):
        self.candidate["diagnostics"][0]["span"] = [1, 8]
        self.reference["diagnostics"][0]["primary"].update(byteStart=1, byteEnd=8)
        with self.assertRaisesRegex(ValueError, "outside"):
            self.compare()

    def test_all_generated_declarations_have_distinct_bodies_and_byte_ranges(self):
        header = "module Callbacks\n// λ\n".encode()
        revisions = list(effects.batches(header))
        bodies = [source[lo:hi].split(b" ", 2)[2] for source, spans in revisions for lo, hi in spans.values()]
        self.assertEqual((len(revisions), len(bodies), len(set(bodies))), (48, 2391, 2391))
        self.assertTrue(all(source[lo:hi].startswith(f"let {name} ".encode())
                            for source, spans in revisions for name, (lo, hi) in spans.items()))
        self.assertEqual(revisions[0][1].keys(), revisions[1][1].keys())


class Revisions(unittest.TestCase):
    def setUp(self):
        self.initial = {"bindings": {"fn": "Unit"}, "diagnostics": [], "warnings": [], "ok": True,
                        "revision": 1, "executions": 3, "edges": 0}
        self.previous = {**self.initial, "revision": 2, "edges": 10, "bindings": {"fn": "Int"}}
        self.repeated = {**self.previous, "executions": 0, "edges": 0}
        self.restored = {**self.initial, "revision": 3}

    def check(self):
        effects.check_replay(self.previous, self.repeated, self.initial, self.restored)

    def test_unchanged_revision_has_no_dependency_walk(self):
        self.check()

    def test_changed_result_without_any_execution(self):
        self.repeated["bindings"] = {}
        with self.assertRaisesRegex(ValueError, "unchanged"):
            self.check()

    def test_dependency_walk_on_repeated_request(self):
        self.repeated["edges"] = 1
        with self.assertRaisesRegex(ValueError, "unchanged"):
            self.check()

    def test_previous_binding_leaks_into_restored_source(self):
        self.restored["bindings"] = self.previous["bindings"]
        with self.assertRaisesRegex(ValueError, "changed bindings"):
            self.check()

    def test_reversion_must_have_a_new_revision(self):
        self.restored["revision"] = 1
        with self.assertRaisesRegex(ValueError, "reverted"):
            self.check()
