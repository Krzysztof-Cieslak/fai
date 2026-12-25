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
import compiler_tests


class SuiteSelection(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.object(ci_tests.cross_os, "cargo_args", return_value=["--package", "fai-runtime"]))

    def selection(self, *paths):
        chosen = ci.classify(paths)
        return {"SCOPE_RESULT": "success", "CI_MODE": chosen["mode"],
                "CI_COMPILER": json.dumps(chosen["compiler"]), "CI_REPORTING": json.dumps(chosen["reporting"]),
                "CI_VSCODE": json.dumps(chosen["vscode"]), "CI_TOOLING": json.dumps(chosen["tooling"]),
                "PACKAGE_SCOPE": chosen["packages"], "CI_COVERAGE": "standard", "CI_STACK_BASE": "",
                "FAI_BOOTSTRAP_TEST_CLIENT": "/compiler kit/bin/fai", "RUNNER_TEMP": "/temp folder"}

    def test_full_linux_uses_instruction_controls_and_only_compiler_fixtures(self):
        jobs = ci_tests.suites(self.selection("compiler/src/Main.fai"), linux=True)
        self.assertEqual(set(jobs), {"native", "compiler", "execution", "integrations"})
        self.assertEqual(jobs["compiler"], [[sys.executable, "-u", "scripts/compiler_tests.py", "--group", "compiler"]])
        self.assertEqual(jobs["execution"], [[sys.executable, "-u", "scripts/compiler_tests.py",
                                              "--group", "execution", "--controls"]])
        self.assertEqual([cmd[1] for cmd in jobs["integrations"][:2]], [
            "scripts/tests/tooling_packaging.py", "scripts/tests/filesystem_toolchain.py"])
        self.assertEqual(jobs["integrations"][-1], ["cargo", "test", "--locked", "--profile", "ci", "--doc"])

    def test_platforms_use_the_same_compiler_suite_and_optimized_runtime_regression(self):
        jobs = ci_tests.suites(self.selection("std/core/Prelude.fai"), linux=False)
        self.assertEqual(jobs["compiler"], [[sys.executable, "-u", "scripts/compiler_tests.py", "--group", "compiler"]])
        self.assertEqual(jobs["execution"], [[sys.executable, "-u", "scripts/compiler_tests.py", "--group", "execution"]])
        self.assertEqual(jobs["native"][0][:5], ["cargo", "nextest", "archive", "--package", "fai-runtime"])
        self.assertIn(["cargo", "test", "--locked", "--release", "-p", "fai-runtime", "--lib",
                       "migrated_task_reads_the_resuming_threads_context"], jobs["integrations"])
        self.assertIn("--launcher", jobs["native"][-2])
        self.assertEqual(jobs["native"][-1][-1], "--integration")

    def test_an_intermediate_linux_run_keeps_the_full_selected_work(self):
        normal = self.selection("compiler/src/Main.fai")
        middle = {**normal, "CI_COVERAGE": "middle", "GITHUB_EVENT_NAME": "pull_request", "CI_PR_BASE": "parent"}
        self.assertEqual(ci_tests.suites(normal, linux=True), ci_tests.suites(middle, linux=True))

    def test_installed_compiler_builds_and_tests_the_launcher_used_by_both_smoke_tests(self):
        jobs = ci_tests.suites(self.selection("Cargo.lock"), linux=True)
        build = next(cmd for cmd in jobs["native"] if "scripts/host_tools.py" in cmd)
        self.assertEqual(build[2:6], ["installer", "--fai", "/compiler kit/bin/fai", "--test"])
        smoke = [cmd for cmd in jobs["native"] if "--launcher" in cmd]
        self.assertEqual([cmd[-2:] for cmd in smoke], [["--launcher", build[-1]]] * 2)
        self.assertNotIn(["cargo", "build"], [cmd[:2] for cmds in jobs.values() for cmd in cmds])

    def test_fai_client_runs_its_named_suites_and_installed_protocol_checks(self):
        jobs = ci_tests.suites(self.selection("compiler/host/client/Client.fai"), linux=False)
        client = "/compiler kit/bin/fai"
        self.assertIn([sys.executable, "scripts/host_tools.py", "client", "--fai", client, "--test"],
                      jobs["integrations"])
        self.assertIn([sys.executable, "scripts/host_tools.py", "client", "--fai", client, "--integration"],
                      jobs["native"])
        self.assertIn([sys.executable, "scripts/benchmark.py", "--fai", client, "--test", "test_loop", "--test"],
                      jobs["integrations"])
        for name in ("client_packages", "client_publish", "client_editor", "client_daemon", "client_native"):
            self.assertIn([sys.executable, f"scripts/tests/{name}.py", "--fai", client], jobs["integrations"])

    def test_linux_runs_native_peer_checks_even_with_cached_rust_tests(self):
        env = self.selection("benchmarks/src/BenchProgram.fai")
        command = [sys.executable, "scripts/benchmark.py", "--fai", "/compiler kit/bin/fai", "--integration"]
        cached = ci_tests.suites({**env, "NATIVE_TESTS_RESTORED": "true"}, linux=True)
        prepare = [sys.executable, "scripts/ci_rust.py", "peer-sources"]
        self.assertLess(cached["integrations"].index(prepare), cached["integrations"].index(command))
        self.assertNotIn(command, ci_tests.suites(env, linux=False)["integrations"])

    def test_native_cache_changes_only_the_build_steps(self):
        env = self.selection("compiler/src/Main.fai")
        fresh = ci_tests.suites(env, linux=True)
        cached = ci_tests.suites({**env, "NATIVE_TESTS_RESTORED": "true"}, linux=True)
        for group in ("compiler", "execution", "integrations"):
            self.assertEqual(fresh[group], cached[group])
        self.assertEqual([cmd[:3] for cmd in cached["native"] if cmd[0] == "cargo"],
                         [["cargo", "nextest", "run"]])
        self.assertIn("--extract-overwrite", cached["native"][0])
        self.assertIn("scripts/host_tools.py", cached["native"][1])
        self.assertEqual(cached["native"][1:], [*fresh["native"][2:-2], fresh["native"][-1]])

    def test_only_an_exact_hit_can_skip_the_test_build(self):
        env = self.selection("compiler/src/Main.fai")
        miss = ci_tests.suites({**env, "NATIVE_TESTS_RESTORED": "false"}, linux=False)
        self.assertEqual(miss["native"][0][:3], ["cargo", "nextest", "archive"])

    def test_a_package_only_diff_needs_no_rust_or_compiler_tests(self):
        env = self.selection("packages/a/src/A.fai")
        del env["FAI_BOOTSTRAP_TEST_CLIENT"]
        self.assertEqual(ci_tests.suites(env, linux=False), {})

    def test_mixed_changes_keep_the_same_compiler_work(self):
        source = "compiler/src/Main.fai"
        self.assertEqual(ci_tests.suites(self.selection(source, "packages/a/src/A.fai"), linux=True),
                         ci_tests.suites(self.selection(source), linux=True))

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

    def test_package_only_selection_cannot_skip_the_package_workflow(self):
        env = self.selection("packages/a/fai.toml")
        env.update(PACKAGE_SCOPE="none")
        with self.assertRaisesRegex(ValueError, "package workflow"):
            ci_tests.suites(env, linux=True)


class ParallelSuites(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(redirect_stdout(io.StringIO()))
        self.enterContext(patch.object(ci, "summary"))

    def test_groups_overlap_but_each_sequence_waits_for_its_previous_command(self):
        barrier = threading.Barrier(2, timeout=30)
        history = {"compiler": [], "integrations": []}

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
        self.assertEqual(history, {"compiler": ["first", "second"], "integrations": ["first", "second"]})
        self.assertNotIn("compiler:", (self.directory / "integrations.log").read_text())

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
            ci_tests.run({"integrations": [["python", "scripts/tests/filesystem_toolchain.py"]]}, self.directory)


class CompilerGroups(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(os.environ, {"RUNNER_TEMP": str(self.directory)}))
        self.enterContext(redirect_stdout(io.StringIO()))
        self.enterContext(patch.object(compiler_tests.native, "run_json", return_value={
            "selfHosted": True, "debugAssertions": True, "target": compiler_tests.compiler.host()[0],
            "sourceId": "matching"}))
        self.enterContext(patch.object(compiler_tests.self_hosted, "sources", return_value="matching"))
        self.enterContext(patch.object(compiler_tests.self_hosted, "verify_identity"))
        self.timed = self.enterContext(patch.object(compiler_tests, "timed"))

    def observed(self, *args):
        self.timed.reset_mock()
        compiler_tests.run(Path(sys.executable), *args)
        return [call.args[0] for call in self.timed.call_args_list]

    def test_linux_groups_cover_the_default_run_once(self):
        expected = self.observed(True)
        self.assertCountEqual(expected, ["compiler tests", "execution checks",
                                         "instruction controls", "allocation controls"])
        self.assertCountEqual(self.observed(False, "compiler") + self.observed(True, "execution"), expected)

    def test_platform_groups_cover_the_default_run_once(self):
        expected = self.observed(False)
        self.assertCountEqual(expected, ["compiler tests", "execution checks"])
        self.assertCountEqual(self.observed(False, "compiler") + self.observed(False, "execution"), expected)


class LanguageSamples(unittest.TestCase):
    def sample_report(self):
        events = [{"kind": "example", "status": "passed"} for _ in range(159)]
        events.extend({"kind": "forall", "status": "passed"} for _ in range(22))
        events.extend({"kind": "test", "status": "passed"} for _ in range(3))
        events.append({"kind": "test", "status": "skipped", "reason": "demonstrates an intentional skip"})
        summary = {"total": 185, "passed": 184, "examples": 159, "properties": 22, "named": 4,
                   "skipped": 1, "filteredOut": 0}
        return {"ok": True, "events": events, "summary": summary}

    def test_preserve_the_documented_sample_skip(self):
        compiler_tests.check_sample_tests(self.sample_report())

    def test_reject_a_filtered_sample_run(self):
        report = self.sample_report()
        report["summary"]["filteredOut"] = 1
        with self.assertRaisesRegex(ValueError, "incomplete language sample"):
            compiler_tests.check_sample_tests(report)

    def test_reject_a_missing_sample_property_despite_a_consistent_summary(self):
        report = self.sample_report()
        del report["events"][159]
        report["summary"].update(total=184, passed=183, properties=21)
        with self.assertRaisesRegex(ValueError, "incomplete language sample"):
            compiler_tests.check_sample_tests(report)

    def test_a_skipped_sample_must_be_the_intentional_skip(self):
        report = self.sample_report()
        report["events"][-1]["reason"] = "unavailable"
        with self.assertRaisesRegex(ValueError, "incomplete language sample"):
            compiler_tests.check_sample_tests(report)
