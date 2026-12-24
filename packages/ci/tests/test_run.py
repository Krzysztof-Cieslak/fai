"""Command selection, report paths and failure propagation for the package matrix."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import packages
import run


class JobTests(unittest.TestCase):
    def setUp(self):
        self.temp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.catalog = {"json": packages.Package("json", Path("json"), ()),
                        "web": packages.Package("web", Path("web"), ("json",))}
        self.enterContext(patch.object(packages, "discover", return_value=self.catalog))
        self.calls = self.enterContext(patch.object(subprocess, "run"))
        self.client = "/pinned compiler/bin/fai"

    def execute(self, selected, checks):
        run.run({"CI_PACKAGES": json.dumps(selected), "CI_PACKAGE_CHECKS": json.dumps(checks)},
                self.client, self.temp)

    def test_checks_keep_locked_command_order_and_reports_outside_caches(self):
        fmt, test, check = list(run.package_tests(["json"], self.client, self.temp / "fai-junit"))
        self.assertEqual(fmt, [self.client, "fmt", "--check", "--locked", "--package", "json"])
        self.assertEqual(test, [self.client, "test", "--locked", "--package", "json",
                                "--seed", "42", "--count", "128", "--deny-focused",
                                "--junit", str(self.temp / "fai-junit/json.xml")])
        self.assertEqual(check, [self.client, "check", "--no-examples", "--locked", "--package", "json"])

    def test_all_native_fixtures_use_the_pinned_client(self):
        names = ["json", "web", "process", "llm", "llm-examples", "logging", "regex"]
        commands = list(run.integrations(names, self.client))
        self.assertEqual([cmd[1] for cmd in commands], [
            "ci/fixtures/json_toolchain.py", "ci/fixtures/web_toolchain.py", "ci/fixtures/process_toolchain.py",
            "ci/fixtures/llm_toolchain.py", "ci/fixtures/logging_toolchain.py", "ci/fixtures/regex_toolchain.py",
            "ci/integrations.py"])
        self.assertTrue(all(cmd[cmd.index("--fai") + 1] == self.client for cmd in commands))
        self.assertIn("--no-dependents", commands[-1])
        self.assertEqual(commands[-1][-len(names):], names)

    def test_private_llm_examples_keep_their_fixture(self):
        self.assertEqual(next(run.integrations(["llm-examples"], self.client))[1], "ci/fixtures/llm_toolchain.py")

    def test_only_integrations_are_run_for_integration_metadata(self):
        self.execute(["web"], [])
        self.assertEqual([cmd.args[0][1] for cmd in self.calls.call_args_list],
                         ["resolve", "ci/fixtures/web_toolchain.py", "ci/integrations.py"])

    def test_empty_selection_still_validates_every_locked_graph(self):
        self.execute([], [])
        self.calls.assert_called_once_with([self.client, "resolve", "--locked"], cwd=packages.ROOT, check=True)

    def test_locked_resolution_failure_prevents_all_execution(self):
        self.calls.side_effect = subprocess.CalledProcessError(1, ["resolve"])
        with self.assertRaises(subprocess.CalledProcessError):
            self.execute(["web"], ["web"])
        self.assertEqual(self.calls.call_count, 1)

    def test_missing_check_selection_cannot_run(self):
        with self.assertRaises(ValueError):
            self.execute(["json"], None)
        self.calls.assert_not_called()

    def test_checks_are_a_subset_of_selected_integrations(self):
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            self.execute(["web"], ["json"])

    def test_duplicate_names_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "selection"):
            self.execute(["json", "json"], [])

    def test_unknown_names_are_rejected(self):
        with self.assertRaisesRegex(packages.PackageError, "unknown"):
            self.execute(["removed"], [])

    def test_consumer_before_dependency_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "unordered"):
            self.execute(["web", "json"], [])

    def test_suites_overlap_with_distinct_daemons_and_finish_after_failure(self):
        barrier = threading.Barrier(2, timeout=20)
        completed = []

        def run_command(command, **options):
            if command[1] == "resolve":
                return
            name = Path(options["env"]["FAI_RUNTIME_DIR"]).name
            if command[1] == "fmt":
                self.assertEqual(name, "contracts")
                barrier.wait()
                raise subprocess.CalledProcessError(1, command)
            self.assertEqual(name, "integrations")
            if command[1].endswith("_toolchain.py"):
                barrier.wait()
            completed.append(command[1])

        self.calls.side_effect = run_command
        with self.assertRaises(subprocess.CalledProcessError):
            self.execute(["web"], ["web"])
        self.assertEqual(completed, ["ci/fixtures/web_toolchain.py", "ci/integrations.py"])

    def test_fixture_timeout_fails_the_job(self):
        self.calls.side_effect = [None, subprocess.TimeoutExpired("fixture", 600)]
        with self.assertRaises(subprocess.TimeoutExpired):
            self.execute(["web"], [])
        self.assertEqual(self.calls.call_args.kwargs["timeout"], 600)
