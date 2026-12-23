"""The development feedback comparison uses real edits and independent repairs."""

from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_feedback as feedback


def samples(task):
    file = feedback.FAI_COMMAND if task == "command" else feedback.FAI_BACKEND
    original = (feedback.ROOT / "compiler" / file).read_text(encoding="utf-8")
    return [{"case": kind, "input": text, "ns": index + 1}
            for index, (kind, text, _) in enumerate(feedback.changes("fai", task, original))]


class Edits(unittest.TestCase):
    def test_compiler_edit_sites_and_repairs_exist(self):
        original = (feedback.ROOT / feedback.RUST_BACKEND).read_text(encoding="utf-8")
        candidate = (feedback.ROOT / "compiler" / feedback.FAI_BACKEND).read_text(encoding="utf-8")
        rust = list(feedback.changes("rust", "diagnostics", original))
        fai = list(feedback.changes("fai", "diagnostics", candidate))
        self.assertEqual([(kind, answer) for kind, _, answer in rust],
                         [(kind, answer) for kind, _, answer in fai])
        self.assertEqual([answer for kind, _, answer in rust if kind == "edit"], [6, 16, 32, 2, 2])
        self.assertEqual(rust[-1], ("repair", original, 10))
        self.assertEqual(fai[-1], ("repair", candidate, 10))

    def test_command_spelling_changes_target_the_original_commands(self):
        source = (feedback.ROOT / feedback.RUST_COMMAND).read_text(encoding="utf-8")
        edits = list(feedback.changes("rust", "command", source))
        self.assertIn('#[command(name = "build-info-0")]', edits[2][1])
        self.assertEqual(edits[-1], ("repair", source, "build-info"))
        self.assertIn('["identify-0"] -> Ok Identify', samples("command")[2]["input"])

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

    def test_cargo_does_not_share_the_working_checkout_target_or_assertions(self):
        with patch.dict(feedback.os.environ, {"CARGO_TARGET_DIR": "/tmp/build", "CARGO_INCREMENTAL": "0",
                                              "FAI_BOOTSTRAP_REPLAY": "/replay", "RUSTFLAGS": "-g"}):
            env = feedback.rust_environment(4)
        self.assertFalse({"CARGO_TARGET_DIR", "FAI_BOOTSTRAP_REPLAY", "RUSTFLAGS"} & env.keys())
        self.assertEqual(env["CARGO_INCREMENTAL"], "1")
        self.assertEqual(env["CARGO_BUILD_JOBS"], "4")

    def test_backend_checks_select_only_the_named_crate(self):
        self.assertEqual(feedback.rust_action("check", "backend"),
                         ["cargo", "check", "--locked", "--offline", "-p", "fai-codegen", "--lib"])

    def test_backend_test_selects_the_original_assertion(self):
        self.assertEqual(feedback.rust_action("test", "backend")[-3:],
                         ["tests::integer_add_is_a_bare_native_op_on_raw_operands", "--", "--exact"])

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
