"""The platform runner preserves test selection and propagates failures across parallel groups."""

from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import ci
import ci_tests
import packages


class SuiteSelection(unittest.TestCase):
    def setUp(self):
        self.catalog = {name: packages.Package(name, Path("packages") / name, (), source_roots=("src",))
                        for name in ("a", "llm-examples", "logging", "process", "regex")}
        self.enterContext(patch.object(packages, "discover", return_value=self.catalog))

    def selection(self, *paths):
        chosen = ci.classify(paths, self.catalog, self.catalog)
        return {"SCOPE_RESULT": "success", "CI_MODE": chosen["mode"],
                "CI_COMPILER": json.dumps(chosen["compiler"]), "CI_REPORTING": json.dumps(chosen["reporting"]),
                "CI_VSCODE": json.dumps(chosen["vscode"]), "CI_TOOLING": json.dumps(chosen["tooling"]),
                "CI_PACKAGES": json.dumps(chosen["packages"]), "PACKAGE_NAMES": " ".join(chosen["packages"]),
                "CI_PACKAGE_CHECKS": json.dumps(chosen["package_checks"]),
                "PACKAGE_CHECK_NAMES": " ".join(chosen["package_checks"]),
                "FAI_BOOTSTRAP_TEST_CLIENT": "/compiler kit/bin/fai", "RUNNER_TEMP": "/temp folder"}

    def test_full_linux_uses_every_package_and_instruction_controls(self):
        jobs = ci_tests.suites(self.selection("compiler/src/Main.fai"), linux=True)
        self.assertEqual(set(jobs), {"native", "compiler", "packages", "integrations"})
        self.assertEqual(jobs["compiler"], [[sys.executable, "-u", "scripts/compiler_tests.py", "--controls"]])
        self.assertEqual([cmd[cmd.index("--package") + 1] for cmd in jobs["packages"] if cmd[1] == "test"],
                         packages.validate(self.catalog))
        self.assertEqual([cmd[1] for cmd in jobs["integrations"]], [
            "scripts/tests/tooling_packaging.py", "scripts/tests/json_toolchain.py",
            "scripts/tests/web_toolchain.py", "scripts/tests/filesystem_toolchain.py",
            "scripts/tests/process_toolchain.py", "scripts/tests/llm_toolchain.py",
            "scripts/tests/logging_toolchain.py", "scripts/tests/regex_toolchain.py",
            "scripts/package_integrations.py"])

    def test_platforms_use_the_same_compiler_suite_and_optimized_runtime_regression(self):
        jobs = ci_tests.suites(self.selection("std/core/Prelude.fai"), linux=False)
        self.assertEqual(jobs["compiler"], [[sys.executable, "-u", "scripts/compiler_tests.py"]])
        self.assertEqual(jobs["native"][0], [sys.executable, "scripts/cross_os.py", "run"])
        self.assertIn(["cargo", "test", "--locked", "--release", "-p", "fai-runtime", "--lib",
                       "migrated_task_reads_the_resuming_threads_context"], jobs["native"])
        self.assertIn("--launcher", jobs["native"][-1])

    def test_a_package_only_diff_needs_no_rust_or_compiler_tests(self):
        jobs = ci_tests.suites(self.selection("packages/a/src/A.fai"), linux=False)
        self.assertEqual(set(jobs), {"packages", "integrations"})
        self.assertEqual([cmd[1] for cmd in jobs["packages"]], ["fmt", "test", "check"])
        self.assertTrue(all(cmd[0] == "/compiler kit/bin/fai" and "--locked" in cmd for cmd in jobs["packages"]))
        self.assertEqual(jobs["integrations"], [[sys.executable, "scripts/package_integrations.py",
                                                "--ci", "--fai", "/compiler kit/bin/fai"]])

    def test_integration_metadata_only_preserves_the_selected_fixture(self):
        jobs = ci_tests.suites(self.selection("packages/llm-examples/ci.json"), linux=True)
        self.assertEqual(set(jobs), {"integrations"})
        self.assertEqual([cmd[1] for cmd in jobs["integrations"]],
                         ["scripts/tests/llm_toolchain.py", "scripts/package_integrations.py"])

    def test_release_only_uses_the_existing_compiler(self):
        jobs = ci_tests.suites(self.selection("scripts/release.py"), linux=False)
        self.assertEqual(jobs, {"integrations": [[sys.executable, "scripts/tests/tooling_packaging.py",
                                                 "--fai", "/compiler kit/bin/fai"]]})

    def test_metadata_only_can_finish_after_workspace_validation(self):
        self.assertEqual(ci_tests.suites(self.selection("README.md"), linux=True), {})

    def test_a_failed_selection_never_reaches_any_suite(self):
        env = self.selection("compiler/src/Main.fai")
        env["SCOPE_RESULT"] = "failure"
        with self.assertRaisesRegex(ValueError, "classification did not succeed"):
            ci_tests.suites(env, linux=True)

    def test_matching_lists_cannot_silently_drop_a_full_build_member(self):
        env = self.selection(".github/workflows/ci.yml")
        env.update(CI_PACKAGES='["a"]', CI_PACKAGE_CHECKS='["a"]', PACKAGE_NAMES="a", PACKAGE_CHECK_NAMES="a")
        with self.assertRaisesRegex(ValueError, "every workspace member"):
            ci_tests.suites(env, linux=True)


class ParallelSuites(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(redirect_stdout(io.StringIO()))
        self.enterContext(patch.object(ci, "summary"))

    def test_groups_overlap_but_each_sequence_waits_for_its_previous_command(self):
        barrier = threading.Barrier(2, timeout=30)
        history = {"compiler": [], "packages": []}

        def execute(cmd, env, stdout, **_):
            name, step = cmd
            if step == "first":
                barrier.wait()
            self.assertEqual(env["FAI_RUNTIME_DIR"], str(self.directory / name))
            history[name].append(step)
            stdout.write(f"{name}: {step}\n".encode())

        groups = {name: [[name, "first"], [name, "second"]] for name in history}
        with patch.object(subprocess, "run", side_effect=execute):
            ci_tests.run(groups, self.directory)
        self.assertEqual(history, {"compiler": ["first", "second"], "packages": ["first", "second"]})
        self.assertNotIn("compiler:", (self.directory / "packages.log").read_text())

    def test_a_failed_command_stops_its_group_and_keeps_other_reports(self):
        def execute(cmd, **_):
            if cmd[0] == "broken":
                raise subprocess.CalledProcessError(1, cmd)
            self.assertEqual(cmd[0], "other")
            (self.directory / "fai-junit/other.xml").write_text("<testsuite/>")

        with patch.object(subprocess, "run", side_effect=execute), self.assertRaisesRegex(ValueError, "native:"):
            ci_tests.run({"native": [["broken", "test"], ["unexpected", "run"]],
                          "compiler": [["other", "test"]]}, self.directory)
        self.assertTrue((self.directory / "fai-junit/other.xml").is_file())

    def test_timeout_is_a_failure(self):
        with patch.object(subprocess, "run", side_effect=subprocess.TimeoutExpired("test", 1)), \
                self.assertRaisesRegex(ValueError, "timed out"):
            ci_tests.run({"integrations": [["python", "scripts/tests/process_toolchain.py"]]}, self.directory)
