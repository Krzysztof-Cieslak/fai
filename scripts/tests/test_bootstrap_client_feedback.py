"""Public feedback samples require equal requests, outcomes and stable daemon identities."""

from pathlib import Path
from subprocess import CompletedProcess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_client_feedback as comparison


class PublicFeedbackTests(unittest.TestCase):
    def setUp(self):
        self.event = {"source": {"file": "tests/ScalarCodeTests.fai"}, "path": ["suite", comparison.TITLE],
                      "kind": "test", "status": "passed"}
        self.reply = {"schemaVersion": 2, "events": [self.event], "ok": True, "diagnostics": [], "total": 1,
                      "passed": 1, "summary": {"failed": 0, "elapsedMs": 5}}

    def fail_instruction(self):
        self.event.update(status="failed", failures=[{"message": "let f x y = x + y", "kind": "assertion",
                                                     "expected": "true", "actual": "false"}])
        self.reply.update(ok=False, diagnostics=[{"code": "FAI6009"}], passed=0)
        self.reply["summary"]["failed"] = 1

    def test_timing_removed_only_in_comparison(self):
        row = comparison.validate("test", "repair", "", self.reply)
        self.assertNotIn("elapsedMs", row["summary"])
        self.assertEqual(self.reply["summary"]["elapsedMs"], 5)

    def test_only_the_instruction_assertion_may_fail(self):
        self.fail_instruction()
        self.assertFalse(comparison.validate("test", "edit", "", self.reply)["ok"])

    def test_execution_error_rejected(self):
        self.fail_instruction()
        self.event["failures"][0]["kind"] = "operation"
        with self.assertRaisesRegex(ValueError, "instruction"):
            comparison.validate("test", "edit", "", self.reply)

    def test_another_assertion_rejected(self):
        self.fail_instruction()
        self.event["failures"][0]["message"] = "unrelated"
        with self.assertRaisesRegex(ValueError, "instruction"):
            comparison.validate("test", "edit", "", self.reply)

    def test_missing_expected_failure_rejected(self):
        with self.assertRaisesRegex(ValueError, "outcome"):
            comparison.validate("test", "edit", "", self.reply)

    def test_repair_must_recover(self):
        self.fail_instruction()
        with self.assertRaisesRegex(ValueError, "outcome"):
            comparison.validate("test", "repair", "", self.reply)

    def test_json_must_report_one_selected_test(self):
        self.reply["total"] = 2
        with self.assertRaisesRegex(ValueError, "wrong compiler test"):
            comparison.validate("test", "setup", "", self.reply)

    def test_byte_position_after_wide_character(self):
        text = "λ\n| _ -> true"
        site = {"file": comparison.feedback.FAI_BACKEND, "byteStart": 10, "byteEnd": 14}
        answer = {"schemaVersion": 1, "ok": False, "diagnostics": [{"code": "FAI3001", "primary": site}]}
        self.assertEqual(comparison.validate("check", "error", text, answer), answer)

    def test_same_byte_range_in_another_file(self):
        site = {"file": "M.fai", "byteStart": 7, "byteEnd": 11}
        answer = {"schemaVersion": 1, "ok": False, "diagnostics": [{"code": "FAI3001", "primary": site}]}
        with self.assertRaisesRegex(ValueError, "diagnostic"):
            comparison.validate("check", "error", "| _ -> true", answer)

    def test_different_artifact(self):
        with self.assertRaisesRegex(ValueError, "output path"):
            comparison.validate("build", "edit", "",
                                {"schemaVersion": 1, "ok": True, "diagnostics": [], "artifact": "prior"})

    def test_alternate_which_daemon_observes_each_edit_first(self):
        self.assertEqual([comparison.order("check", n)[0] for n in range(2, 17, 3)],
                         ["rust", "fai", "rust", "fai", "rust"])

    def test_reverse_order_on_each_build_repair(self):
        self.assertEqual([comparison.order("build", n)[0] for n in range(2, 6)], ["rust", "fai", "fai", "rust"])

    def test_no_silent_daemon_fallback(self):
        with patch.object(comparison.compatibility, "process", return_value=CompletedProcess([], 0, b"absent", b"")):
            with self.assertRaisesRegex(ValueError, "live daemon"):
                comparison.status("fai", {"toolBuildId": "expected"}, Path(), {})

    def test_reject_other_compiler_daemon(self):
        result = CompletedProcess([], 0, b"running tool A pid 99", b"")
        with patch.object(comparison.compatibility, "process", return_value=result):
            with self.assertRaisesRegex(ValueError, "live daemon"):
                comparison.status("fai", {"toolBuildId": "tool B"}, Path(), {})
