"""A disabled optimization must reach the intended Fai allocation assertion."""

from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_costs as costs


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
