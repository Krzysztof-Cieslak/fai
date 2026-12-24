"""A green package matrix accounts for all selected Fai test reports."""

import io
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import reports


class Reports(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.output = io.StringIO()

    def report(self, name, result="", **counts):
        values = {"tests": 1, "skipped": 0, "failures": 0, "errors": 0, "time": 0.75, **counts}
        attrs = " ".join(f'{key}="{value}"' for key, value in values.items())
        (self.root / f"{name}.xml").write_text(
            f'<testsuites {attrs}><testsuite name="fai test" {attrs}>'
            f'<testcase name="case">{result}</testcase></testsuite></testsuites>')

    def test_plain_and_tls_postgres_suites_on_linux(self):
        self.assertEqual(reports.expected_reports(["postgres"], ["postgres"], True),
                         {"postgres", "postgres-plain", "postgres-tls"})

    def test_postgres_examples_select_the_plain_suite_on_other_hosts(self):
        self.assertEqual(reports.expected_reports([], ["postgres-examples"], False), {"postgres-plain"})

    def test_process_interop_even_when_only_integrations_run(self):
        self.assertEqual(reports.expected_reports([], ["process"], True), {"process-interop"})

    def test_metadata_only_run_can_have_no_reports(self):
        self.assertTrue(reports.summarize(self.root, set(), self.output))

    def test_all_expected_reports_pass_with_skips(self):
        self.report("web")
        self.report("json", "<skipped/>", skipped=1)
        self.assertTrue(reports.summarize(self.root, {"json", "web"}, self.output))
        self.assertIn("**1 passed**, **0 failed**, 1 skipped", self.output.getvalue())

    def test_missing_report_preserves_the_available_summary(self):
        self.report("web")
        self.assertFalse(reports.summarize(self.root, {"json", "web"}, self.output))
        self.assertIn("| web | 1 |", self.output.getvalue())
        self.assertIn("Missing reports: json", self.output.getvalue())

    def test_stale_report_is_rejected(self):
        self.report("web")
        self.assertFalse(reports.summarize(self.root, set(), self.output))

    def test_inconsistent_totals_fail(self):
        self.report("json", tests=2)
        self.assertFalse(reports.summarize(self.root, {"json"}, self.output))

    def test_invalid_duration_fails(self):
        self.report("json", time="nan")
        self.assertFalse(reports.summarize(self.root, {"json"}, self.output))

    def test_malformed_xml_does_not_hide_the_next_report(self):
        (self.root / "json.xml").write_text("<")
        self.report("web")
        self.assertFalse(reports.summarize(self.root, {"json", "web"}, self.output))
        self.assertIn("| web | 1 |", self.output.getvalue())

    def test_assertion_failure_identifies_its_case(self):
        self.report("json", "<failure/>", failures=1)
        self.assertFalse(reports.summarize(self.root, {"json"}, self.output))
        self.assertIn("json: case", self.output.getvalue())

    def test_runner_error_is_a_failure(self):
        self.report("json", "<error/>", errors=1)
        self.assertFalse(reports.summarize(self.root, {"json"}, self.output))
        self.assertIn("**1 failed**", self.output.getvalue())
