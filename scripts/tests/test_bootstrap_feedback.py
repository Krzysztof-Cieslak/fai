"""The development feedback comparison uses real edits and independent repairs."""

from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_feedback as feedback


def samples(task):
    file = feedback.FAI_COMMAND if task == "command" else feedback.FAI_BACKEND
    original = (feedback.ROOT / "compiler" / file).read_text(encoding="utf-8")
    return [{"case": kind, "input": text, "ns": index + 1}
            for index, (kind, text, _) in enumerate(feedback.changes(task, original))]


def diagnostics():
    return [{"case": "setup", "queries": 58791, "edges": 0, "retained": 58791, "revision": 357},
            {"case": "unchanged", "queries": 0, "edges": 0, "retained": 58791, "revision": 357},
            {"case": "edit", "queries": 55, "edges": 889, "retained": 58792, "revision": 358},
            {"case": "error", "queries": 55, "edges": 98, "retained": 58792, "revision": 359},
            {"case": "repair", "queries": 55, "edges": 99, "retained": 58792, "revision": 360}]


class Edits(unittest.TestCase):
    def test_new_constructor_lookup_in_a_warm_workspace(self):
        feedback.diagnostic_work(diagnostics())

    def test_local_execution_count_cannot_mask_workspace_revalidation(self):
        work = diagnostics()
        work[2]["edges"] = 104548
        with self.assertRaisesRegex(ValueError, "edit: local diagnostic visited 104548"):
            feedback.diagnostic_work(work)

    def test_edge_limit_also_applies_to_repairs(self):
        work = diagnostics()
        work[-1]["edges"] = 2049
        with self.assertRaisesRegex(ValueError, "repair: local diagnostic"):
            feedback.diagnostic_work(work)

    def test_inclusive_edge_budget_on_a_failed_edit(self):
        work = diagnostics()
        work[3]["edges"] = 2048
        feedback.diagnostic_work(work)

    def test_missing_dependency_count_is_detected(self):
        work = diagnostics()
        work[3]["edges"] = 0
        with self.assertRaisesRegex(ValueError, "error: local diagnostic"):
            feedback.diagnostic_work(work)

    def test_unchanged_input_cannot_walk_edges(self):
        work = diagnostics()
        work[1]["edges"] = 1
        with self.assertRaisesRegex(ValueError, "unchanged request"):
            feedback.diagnostic_work(work)

    def test_repair_requires_a_new_revision(self):
        work = diagnostics()
        work[-1]["revision"] -= 1
        with self.assertRaisesRegex(ValueError, "incremental diagnostic"):
            feedback.diagnostic_work(work)

    def test_new_constructor_cannot_retain_unbounded_queries(self):
        work = diagnostics()
        work[2]["retained"] += len(feedback.OPERATIONS)
        with self.assertRaisesRegex(ValueError, "workspace growth"):
            feedback.diagnostic_work(work)

    def test_repair_cannot_discard_the_workspace(self):
        work = diagnostics()
        work[-1]["retained"] = 1
        with self.assertRaisesRegex(ValueError, "eviction"):
            feedback.diagnostic_work(work)

    def test_compiler_edit_sites_and_repairs_exist(self):
        original = (feedback.ROOT / "compiler" / feedback.FAI_BACKEND).read_text(encoding="utf-8")
        edits = list(feedback.changes("diagnostics", original))
        self.assertEqual([answer for kind, _, answer in edits if kind == "edit"], [6, 16, 32, 2, 2])
        self.assertEqual(edits[-1], ("repair", original, 10))

    def test_command_spelling_changes_target_the_original_command(self):
        source = (feedback.ROOT / "compiler" / feedback.FAI_COMMAND).read_text(encoding="utf-8")
        edits = list(feedback.changes("command", source))
        self.assertIn('["identify-0"] -> Ok Identify', edits[2][1])
        self.assertEqual(edits[-1], ("repair", source, "identify"))

    def test_ambiguous_edit_anchor_fails(self):
        with self.assertRaisesRegex(ValueError, "one edit site"):
            feedback.replace_one("xyxy", "xy", "zz")

    def test_edited_type_error_tracks_utf8_byte_offsets(self):
        source = "// λ\n| _ -> true"
        feedback.diagnostic_result(source, "key", {
            "diagnostics": [{"code": "FAI3001", "path": "key", "span": [13, 17]}]})

    def test_diagnostic_from_an_unrelated_file_fails(self):
        with self.assertRaisesRegex(ValueError, "edited branch"):
            feedback.diagnostic_result("| _ -> true", "key", {
                "diagnostics": [{"code": "FAI3001", "path": "other", "span": [7, 11]}]})

    def test_reusing_a_span_after_a_wider_edit_fails(self):
        with self.assertRaisesRegex(ValueError, "edited branch"):
            feedback.diagnostic_result("x| _ -> true", "key", {
                "diagnostics": [{"code": "FAI3001", "path": "key", "span": [7, 11]}]})

    def test_metrics_exclude_setup_and_separate_repair(self):
        rows = samples("backend")
        rows[0]["ns"] = 1_000_000
        result = feedback.metrics(rows)
        self.assertEqual(result["edit"], {"count": 5, "minNs": 3, "medianNs": 7, "maxNs": 11})
        self.assertEqual(result["repair"]["medianNs"], 8)
        self.assertNotIn("setup", result)

    def test_missing_diagnostic_runs_fail(self):
        with self.assertRaisesRegex(ValueError, "incomplete"):
            feedback.metrics(samples("backend"), diagnostics=True)

    def test_a_skipped_repair_fails(self):
        with self.assertRaisesRegex(ValueError, "incomplete"):
            feedback.metrics(samples("command")[:-1])

    def test_a_repeated_change_cannot_count_twice(self):
        rows = samples("command")
        rows[4] = rows[2]
        with self.assertRaisesRegex(ValueError, "repeated"):
            feedback.metrics(rows)

    def test_an_edit_left_in_the_source_is_detected(self):
        rows = samples("diagnostics")
        rows[-1]["input"] = rows[-2]["input"]
        with self.assertRaisesRegex(ValueError, "repair"):
            feedback.metrics(rows, diagnostics=True)

    def test_project_includes_every_executable_and_test_source(self):
        project = feedback.ROOT / "compiler"
        inputs = feedback.catalog(project)
        self.assertEqual(set(inputs), {p.relative_to(project).as_posix()
                                      for name in ("tests", "src", "bench")
                                      for p in (project / name).rglob("*.fai")})
        self.assertEqual(len({key for key, _, _ in inputs.values()}), len(inputs))
        self.assertEqual(inputs["tests/ScalarCodeTests.fai"][2], "T")
        self.assertTrue(inputs["src/Main.fai"][2].startswith("E"))
        self.assertEqual(inputs[feedback.FAI_COMMAND][2], "L")
