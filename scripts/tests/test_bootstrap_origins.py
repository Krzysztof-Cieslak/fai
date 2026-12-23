"""Replaying synthetic library origins must never accept ordinary files as trusted inputs."""

from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cases as cases
from bootstrap_observations import Difference
import bootstrap_origins as origins
import bootstrap_rebuild as rebuild


class SyntheticOrigins(unittest.TestCase):
    def setUp(self):
        self.user = "module User\n\n// π\nlet bad = A.helper 1\n"
        self.provider = "module A\n\ninternal helper : Int -> Int\nlet helper x = x\n"
        self.case = {"library": "origin", "kind": "originResolution", "name": "user", "query": True,
                     "files": [["<std>/A.fai", self.provider], ["User.fai", self.user]],
                     "focus": "User.fai", "expected": [["FAI2020", "error", 29, 37,
                                                       "`helper` is internal to the standard library"]]}
        files, _, path = origins.identify(self.case)
        problem = {"path": path, "message": "`helper` is internal to the standard library",
                   "code": "FAI2020", "span": [29, 45]}
        self.row = {"files": files, "focus": path,
                    "observation": {"schemaVersion": 1, "ok": False, "diagnostics": [problem], "warnings": []}}

    def test_the_observer_remains_unprivileged(self):
        self.assertEqual(self.row["focus"], "User.fai")
        self.assertEqual([r[0] for r in self.row["files"]], [False, True])
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "unprivileged"):
                cases.write_inputs(Path(tmp), self.case)
            self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_the_original_byte_span_and_measured_message_are_delivered(self):
        observed = origins.measure(self.case, self.row)
        self.assertEqual(origins.compare(self.case, observed), {"originResolution": 1})
        [(code, level, start, end, message)] = observed["answer"]
        self.assertEqual((code, level, self.user.encode()[start:end]), ("FAI2020", "error", b"A.helper"))
        self.assertIn("standard library", message)

    def test_relocation_does_not_collapse_separate_type_uses(self):
        source = "module User\n\ng : A.Box -> A.Box\n"
        spelling = source.replace("A.", "TextCells.")
        _, positions, _ = origins.spelling(source, False)
        start = spelling.rindex("TextCells.Box")
        self.assertEqual(positions[start], source.rindex("A.Box"))
        self.assertEqual(positions[start + len("TextCells.Box")], source.rindex("A.Box") + 5)

    def test_a_range_cannot_start_partway_through_the_inserted_module_name(self):
        self.row["observation"]["diagnostics"][0]["span"][0] += 1
        with self.assertRaisesRegex(ValueError, "range"):
            origins.measure(self.case, self.row)

    def test_changing_only_the_provider_invalidates_the_observation(self):
        self.case["files"][0][1] += "// shifted\n"
        with self.assertRaisesRegex(Difference, "source identity"):
            origins.measure(self.case, self.row)

    def test_changing_the_target_module_invalidates_the_observation(self):
        self.row["files"][1][2] = "a" * 64
        with self.assertRaisesRegex(Difference, "source identity"):
            origins.measure(self.case, self.row)

    def test_the_filename_cannot_change_the_origin(self):
        self.case["files"][1][0] = self.case["focus"] = "<std>/User.fai"
        with self.assertRaisesRegex(ValueError, "fixture label"):
            origins.identify(self.case)

    def test_an_extra_source_is_rejected(self):
        self.case["files"].append(["M.fai", "module M"])
        with self.assertRaisesRegex(ValueError, "origin fixture"):
            origins.identify(self.case)

    def test_a_missing_observer_is_rejected(self):
        del self.case["files"][1]
        with self.assertRaisesRegex(ValueError, "origin fixture"):
            origins.identify(self.case)

    def test_two_different_fixtures_are_required_for_different_providers(self):
        rows = [deepcopy(self.row) for _ in range(12)]
        with self.assertRaisesRegex(ValueError, "duplicate"):
            origins.index(rows)

    def test_a_warning_is_not_an_error(self):
        reply = self.row["observation"]
        reply.update(ok=True, warnings=reply["diagnostics"], diagnostics=[])
        observed = origins.measure(self.case, self.row)
        with self.assertRaisesRegex(Difference, "located resolution"):
            origins.compare(self.case, observed)

    def test_the_origin_description_must_match(self):
        self.row["observation"]["diagnostics"][0]["message"] = "`helper` is internal to its package"
        with self.assertRaisesRegex(Difference, "located resolution"):
            origins.compare(self.case, origins.measure(self.case, self.row))

    def test_recorded_assertion_must_use_the_measured_diagnostic(self):
        entry = origins.measure(self.case, self.row)
        entry["driver"] = {"origins": [rebuild.digest(self.row["files"])]}
        entry["answer"][0][-1] = "wrong origin"
        result = {"status": "observed", "queryAssertions": True, "observations": [{
            "kind": "originResolution", "input": rebuild.digest(self.case),
            "evidence": entry, "assertions": {"originResolution": 1}}]}
        with self.assertRaisesRegex(Difference, "fixture answer"):
            cases.inventory({"fai-resolve": {"test": [self.case]}}, {"fai-resolve": {"test": result}})
