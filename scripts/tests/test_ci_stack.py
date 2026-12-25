"""Stack position, revision binding, and cumulative change selection."""

from contextlib import redirect_stdout
import copy
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import ci
import ci_stack


class StackSelection(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.event = self.root / "event.json"
        self.action = "opened"
        self.env = {"GITHUB_EVENT_NAME": "pull_request", "GITHUB_EVENT_PATH": str(self.event),
                    "GITHUB_REPOSITORY": "owner/repo", "GITHUB_RUN_ATTEMPT": "1", "CHANGE_BASE": "b" * 40}
        self.pr = {
            "number": 7, "state": "open",
            "base": {"ref": "lower", "sha": "b" * 40, "repo": {"full_name": "owner/repo"}},
            "head": {"ref": "feature", "sha": "c" * 40, "repo": {"full_name": "owner/repo"}},
            "stack": {"number": 9, "size": 3, "position": 2, "base": {"ref": "main", "sha": "a" * 40}},
        }
        self.live = copy.deepcopy(self.pr)
        self.lookup = self.enterContext(patch.object(ci_stack, "current_pr", return_value=self.live))
        self.delay = self.enterContext(patch.object(ci_stack.time, "sleep"))
        self.ancestry = self.enterContext(patch.object(ci_stack, "ancestor", return_value=True))
        self.resolve = self.enterContext(patch.object(ci_stack.subprocess, "check_output", return_value="a" * 40))

    def select(self):
        self.event.write_text(json.dumps({"action": self.action, "pull_request": self.pr}))
        return ci_stack.select(self.root, self.env)

    def target_main(self, position=1, size=3):
        self.pr["base"].update(ref="main", sha="a" * 40)
        self.env["CHANGE_BASE"] = self.pr["base"]["sha"]
        self.pr["stack"].update(position=position, size=size)
        self.live.update(copy.deepcopy(self.pr))

    def cumulative(self):
        selected = self.select()
        self.assertEqual((selected.coverage, selected.stack_base), ("cumulative", "a" * 40))

    def test_push_needs_no_pull_request_or_api(self):
        self.assertEqual(ci_stack.select(self.root, {"GITHUB_EVENT_NAME": "push"}), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_unlinked_pull_request_into_main_keeps_all_platforms(self):
        self.target_main()
        del self.pr["stack"]
        del self.live["stack"]
        self.assertEqual(self.select(), ci_stack.Selection())
        self.delay.assert_called_once_with(15)

    def test_standalone_updates_do_not_wait_for_a_stack(self):
        self.target_main()
        self.action = "synchronize"
        self.pr["stack"] = self.live["stack"] = None
        self.assertEqual(self.select(), ci_stack.Selection())
        self.delay.assert_not_called()

    def test_first_of_two_defers_only_macos(self):
        self.target_main(size=2)
        selected = self.select()
        self.assertEqual((selected.coverage, selected.stack_base), ("bottom", ""))
        self.assertIn("macOS", selected.reason)
        self.lookup.assert_called_once_with("owner/repo", 7)
        self.delay.assert_not_called()

    def test_lowest_unmerged_can_have_position_greater_than_one(self):
        self.target_main(position=2)
        self.assertEqual(self.select().coverage, "bottom")

    def test_only_remaining_layer_is_the_tip(self):
        self.target_main(position=3)
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_single_layer_stack_keeps_all_platforms(self):
        self.target_main(size=1)
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_new_bottom_can_be_linked_after_the_opened_event(self):
        self.target_main()
        self.pr.pop("stack")
        self.live["stack"]["base"].pop("sha")
        self.lookup.side_effect = [self.pr, self.live]
        self.assertEqual(self.select().coverage, "bottom")
        self.delay.assert_called_once_with(15)
        self.assertEqual(self.lookup.call_count, 2)

    def test_bottom_rerun_qualifies_a_partial_merge_into_main(self):
        self.target_main()
        self.env["GITHUB_RUN_ATTEMPT"] = "2"
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_bottom_with_a_different_live_head_keeps_macos(self):
        self.target_main()
        self.live["head"]["sha"] = "d" * 40
        self.assertEqual(self.select(), ci_stack.Selection())

    def test_bottom_with_a_mismatched_event_trunk_keeps_macos(self):
        self.target_main()
        self.pr["stack"]["base"]["sha"] = "d" * 40
        self.assertEqual(self.select(), ci_stack.Selection())

    def test_bottom_with_a_moved_live_trunk_keeps_macos(self):
        self.target_main()
        self.live["stack"]["base"]["sha"] = "d" * 40
        self.assertEqual(self.select(), ci_stack.Selection())

    def test_bottom_that_becomes_the_tip_keeps_macos(self):
        self.target_main()
        self.live["stack"]["size"] = 1
        self.assertEqual(self.select(), ci_stack.Selection())

    def test_bottom_with_no_live_confirmation_keeps_macos(self):
        self.target_main()
        self.lookup.side_effect = subprocess.TimeoutExpired("gh", 10)
        self.assertEqual(self.select(), ci_stack.Selection())

    def test_unknown_attempt_cannot_defer_macos_at_the_bottom(self):
        self.target_main()
        del self.env["GITHUB_RUN_ATTEMPT"]
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_malformed_stack_base_keeps_the_trunk_comparison(self):
        self.pr["stack"]["base"] = "main"
        self.cumulative()
        self.lookup.assert_not_called()

    def test_first_position_above_main_cannot_authorize_deferral(self):
        self.pr["stack"]["position"] = self.live["stack"]["position"] = 1
        self.cumulative()

    def test_bottom_of_a_fork_keeps_standard_checks(self):
        self.target_main()
        self.pr["head"]["repo"]["full_name"] = "other/repo"
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_divergent_bottom_keeps_all_platforms(self):
        self.target_main()
        self.ancestry.return_value = False
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_fork_never_defers_platform_checks(self):
        self.pr["head"]["repo"]["full_name"] = "other/repo"
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_other_trunks_keep_normal_selection(self):
        self.pr["stack"]["base"]["ref"] = "release"
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_top_keeps_cumulative_checks_even_if_stack_grows(self):
        self.pr["stack"]["size"] = 2
        self.cumulative()
        self.lookup.assert_not_called()

    def test_intermediate_revision_limits_platforms(self):
        selected = self.select()
        self.assertEqual((selected.coverage, selected.stack_base), ("middle", ""))
        self.lookup.assert_called_once_with("owner/repo", 7)
        self.delay.assert_not_called()

    def test_newly_linked_pr_reads_the_pinned_trunk_from_checkout(self):
        self.pr.pop("stack")
        self.live["stack"]["base"]["sha"] = None
        self.assertEqual(self.select().coverage, "middle")
        self.assertIn("refs/remotes/origin/main^{commit}", self.resolve.call_args.args[0])

    def test_late_link_gets_one_bounded_retry(self):
        self.pr["stack"] = None
        self.lookup.side_effect = [self.pr, self.live]
        self.assertEqual(self.select().coverage, "middle")
        self.delay.assert_called_once_with(15)
        self.assertEqual(self.lookup.call_count, 2)

    def test_unlinked_non_main_pr_does_not_suppress_an_earlier_change(self):
        self.pr["stack"] = self.live["stack"] = None
        self.cumulative()
        self.assertEqual(self.lookup.call_count, 2)

    def test_full_rerun_promotes_an_intermediate_pull_request(self):
        self.env["GITHUB_RUN_ATTEMPT"] = "2"
        self.cumulative()
        self.lookup.assert_not_called()

    def test_missing_attempt_cannot_select_linux_only(self):
        del self.env["GITHUB_RUN_ATTEMPT"]
        self.cumulative()

    def test_different_live_head_cannot_authorize_this_run(self):
        self.live["head"]["sha"] = "d" * 40
        self.cumulative()

    def test_retargeted_base_invalidates_the_snapshot(self):
        self.live["base"]["ref"] = "other"
        self.cumulative()

    def test_moved_stack_trunk_never_reduces_coverage(self):
        self.live["stack"]["base"]["sha"] = "d" * 40
        self.cumulative()

    def test_reordered_layer_cannot_use_a_previous_position(self):
        self.live["stack"]["size"] = 4
        self.live["stack"]["position"] = 3
        self.cumulative()

    def test_an_unstacked_pr_does_not_reuse_its_old_role(self):
        self.live["stack"] = None
        self.cumulative()
        self.delay.assert_not_called()

    def test_invalid_stack_field_is_not_a_position(self):
        self.live["stack"]["position"] = True
        self.cumulative()

    def test_failed_lookup_keeps_all_platforms(self):
        self.lookup.side_effect = subprocess.TimeoutExpired("gh", 10)
        self.cumulative()

    def test_malformed_api_response_keeps_all_platforms(self):
        self.lookup.return_value = {}
        self.cumulative()

    def test_a_divergent_stack_cannot_defer_platforms(self):
        self.ancestry.side_effect = [True, False]
        self.cumulative()
        self.lookup.assert_not_called()

    def test_inconsistent_layer_diff_keeps_all_platforms(self):
        self.env["CHANGE_BASE"] = "d" * 40
        self.cumulative()

    def test_no_usable_trunk_selects_all_suites(self):
        self.pr["stack"]["base"]["sha"] = None
        self.resolve.side_effect = subprocess.CalledProcessError(128, "git")
        selection = self.select()
        self.assertEqual(selection.coverage, "cumulative")
        result = ci.scope(self.root, self.env["CHANGE_BASE"], stack_base=selection.stack_base)
        self.assertEqual((result["compiler"], result["packages"]), (True, "all"))

    def test_release_verification_ignores_stack_settings(self):
        with patch.dict(os.environ, self.env), patch.object(sys, "argv", ["ci.py", "scope", "--stack", "--force-full"]), \
                redirect_stdout(io.StringIO()) as output:
            ci.main()
        result = json.loads(output.getvalue())
        self.assertEqual((result["coverage"], result["compiler"], result["packages"]), ("standard", True, "none"))
        self.lookup.assert_not_called()


class StackDiff(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.git("init", "-b", "main")
        self.git("config", "user.name", "CI")
        self.git("config", "user.email", "test@example.invalid")
        self.source = self.root / "Compiler.fai"
        self.source.write_text("original")
        self.base = self.commit()
        self.git("update-ref", "refs/remotes/origin/main", self.base)
        self.source.write_text("edited")
        self.lower = self.commit()

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-m", "Change inputs")
        return self.git("rev-parse", "HEAD")

    def test_docs_tip_above_compiler_still_requires_compiler_checks(self):
        (self.root / "README.md").write_text("guide")
        head = self.commit()
        self.assertTrue(ci_stack.ancestor(self.root, self.lower, head))
        self.assertEqual(ci.scope(self.root, self.lower)["mode"], "docs")
        self.assertEqual(ci.scope(self.root, self.lower, stack_base=self.base)["mode"], "compiler")

    def test_top_keeps_both_independent_workflows(self):
        (self.root / "packages").mkdir()
        (self.root / "packages/Library.fai").write_text("module Library")
        self.commit()
        result = ci.scope(self.root, self.lower, stack_base=self.base)
        self.assertEqual((result["compiler"], result["packages"]), (True, "changed"))

    def test_top_revert_keeps_the_layer_check(self):
        self.source.write_text("original")
        self.commit()
        self.assertEqual(ci.scope(self.root, self.base)["mode"], "docs")
        self.assertEqual(ci.scope(self.root, self.lower, stack_base=self.base)["mode"], "compiler")

    def test_late_linked_bottom_uses_its_direct_base_and_real_ancestry(self):
        repo = {"full_name": "owner/repo"}
        pr = {"number": 14, "state": "open",
              "base": {"ref": "main", "repo": repo, "sha": self.base},
              "head": {"ref": "lower", "repo": repo, "sha": self.lower}}
        live = {**pr, "stack": {"number": 16, "position": 1, "size": 2,
                                "base": {"ref": "main", "sha": self.base}}}
        event = self.root / "event.json"
        event.write_text(json.dumps({"action": "opened", "pull_request": pr}))
        env = {"CHANGE_BASE": self.base, "GITHUB_EVENT_NAME": "pull_request", "GITHUB_REPOSITORY": "owner/repo",
               "GITHUB_EVENT_PATH": str(event), "GITHUB_RUN_ATTEMPT": "1"}
        with patch.object(ci_stack, "current_pr", return_value=live):
            decision = ci_stack.select(self.root, env)
        self.assertEqual((decision.coverage, decision.stack_base), ("bottom", ""))
        self.assertEqual(ci.scope(self.root, self.base, stack_base=decision.stack_base)["mode"], "compiler")

    def test_output_pins_the_same_cumulative_base_for_both_workflows(self):
        (self.root / "README.md").write_text("guide")
        current = self.commit()
        event = self.root / "event.json"
        repo = {"full_name": "owner/repo"}
        event.write_text(json.dumps({"pull_request": {
            "number": 15, "base": {"ref": "lower", "repo": repo, "sha": self.lower},
            "head": {"ref": "upper", "repo": repo, "sha": current},
            "stack": {"number": 16, "position": 2, "size": 2, "base": {"ref": "main", "sha": self.base}},
        }}))
        output = self.root / "output"
        env = {"CHANGE_BASE": self.lower, "GITHUB_EVENT_NAME": "pull_request", "GITHUB_REPOSITORY": "owner/repo",
               "GITHUB_EVENT_PATH": str(event), "GITHUB_RUN_ATTEMPT": "1", "GITHUB_OUTPUT": str(output),
               "GITHUB_STEP_SUMMARY": str(self.root / "summary")}
        with patch.dict(os.environ, env), patch.object(ci, "ROOT", self.root), \
                patch.object(sys, "argv", ["ci.py", "scope", "--github-output", "--stack"]), redirect_stdout(io.StringIO()):
            ci.main()
        selected = dict(row.split("=", 1) for row in output.read_text().splitlines())
        self.assertEqual((selected["coverage"], selected["stack_base"], selected["compiler"]),
                         ("cumulative", self.base, "true"))


class PlatformGate(unittest.TestCase):
    def setUp(self):
        self.env = {"SCOPE_RESULT": "success", "CI_MODE": "compiler", "CI_COMPILER": "true",
                    "CI_TOOLING": '["junit","performance","release"]', "CI_REPORTING": "true", "CI_VSCODE": "true",
                    "CI_COVERAGE": "middle", "CI_STACK_BASE": "", "PACKAGE_SCOPE": "none",
                    "GITHUB_EVENT_NAME": "pull_request", "CI_PR_BASE": "lower", "GITHUB_BASE_REF": "lower",
                    "RUNNER_OS": "Linux"}

    def require(self, platform, **changes):
        env = {**self.env, **changes}
        ci.validated_selection(env)
        return ci_stack.platform(env, platform)

    def test_a_middle_linux_job_keeps_compiler_and_native_checks(self):
        self.assertEqual(self.require("ubuntu-latest"), {"deferred": False, "compiler": True, "prepare": True})

    def test_bottom_macos_validates_on_linux_without_preparing_a_compiler(self):
        work = self.require("macos-latest", CI_COVERAGE="bottom", CI_PR_BASE="main")
        self.assertEqual(work, {"deferred": True, "compiler": False, "prepare": False})

    def test_bottom_macos_requires_the_linux_wrapper(self):
        with self.assertRaisesRegex(ValueError, "expected Linux"):
            self.require("macos-latest", CI_COVERAGE="bottom", CI_PR_BASE="main", RUNNER_OS="macOS")

    def test_bottom_windows_still_uses_the_windows_host(self):
        work = self.require("windows-latest", CI_COVERAGE="bottom", CI_PR_BASE="main", RUNNER_OS="Windows")
        self.assertEqual(work, {"deferred": False, "compiler": True, "prepare": True})

    def test_bottom_windows_cannot_substitute_linux_for_native_work(self):
        with self.assertRaisesRegex(ValueError, "expected Windows"):
            self.require("windows-latest", CI_COVERAGE="bottom", CI_PR_BASE="main")

    def test_bottom_linux_keeps_the_selected_suites(self):
        work = self.require("ubuntu-latest", CI_COVERAGE="bottom", CI_PR_BASE="main")
        self.assertEqual(work, {"deferred": False, "compiler": True, "prepare": True})

    def test_bottom_cannot_claim_a_different_target_branch(self):
        with self.assertRaisesRegex(ValueError, "main"):
            self.require("macos-latest", CI_COVERAGE="bottom")

    def test_push_cannot_defer_macos_with_bottom_coverage(self):
        with self.assertRaisesRegex(ValueError, "pull request"):
            self.require("macos-latest", CI_COVERAGE="bottom", CI_PR_BASE="main", GITHUB_EVENT_NAME="push")

    def test_bottom_cannot_claim_a_cumulative_diff(self):
        with self.assertRaisesRegex(ValueError, "inconsistent stack base"):
            self.require("macos-latest", CI_COVERAGE="bottom", CI_PR_BASE="main", CI_STACK_BASE="a" * 40)

    def test_cumulative_macos_runs_native_tests(self):
        work = self.require("macos-latest", CI_COVERAGE="cumulative", CI_STACK_BASE="a" * 40, RUNNER_OS="macOS")
        self.assertEqual(work, {"deferred": False, "compiler": True, "prepare": True})

    def test_branch_protection_can_target_main_while_the_layer_targets_its_predecessor(self):
        self.assertTrue(self.require("macos-latest", GITHUB_BASE_REF="main")["deferred"])

    def test_tip_uses_the_event_base_even_when_the_runner_reports_the_trunk(self):
        work = self.require("windows-latest", GITHUB_BASE_REF="main", CI_COVERAGE="cumulative",
                            CI_STACK_BASE="d" * 40, RUNNER_OS="Windows")
        self.assertTrue(work["compiler"])

    def test_a_middle_windows_job_defers_compiler_and_packaging(self):
        self.assertEqual(self.require("windows-latest"), {"deferred": True, "compiler": False, "prepare": False})

    def test_a_middle_macos_job_explains_what_it_checked(self):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        output, summary = directory / "output", directory / "summary"
        env = {**self.env, "GITHUB_OUTPUT": str(output), "GITHUB_STEP_SUMMARY": str(summary)}
        with patch.dict(os.environ, env), patch.object(sys, "argv", ["ci.py", "require", "--platform", "macos-latest"]), \
                redirect_stdout(io.StringIO()):
            ci.main()
        self.assertIn("macos-latest deferred", summary.read_text())
        self.assertIn("Rerun all jobs", summary.read_text())
        self.assertEqual(dict(line.split("=") for line in output.read_text().splitlines()),
                         {"deferred": "true", "compiler": "false", "prepare": "false"})

    def test_a_tip_runs_the_selected_suites_on_the_windows_host(self):
        work = self.require("windows-latest", CI_COVERAGE="cumulative", CI_STACK_BASE="d" * 40, RUNNER_OS="Windows")
        self.assertEqual(work, {"deferred": False, "compiler": True, "prepare": True})

    def test_a_standard_macos_job_uses_its_native_runner(self):
        work = self.require("macos-latest", CI_COVERAGE="standard", GITHUB_BASE_REF="main", RUNNER_OS="macOS")
        self.assertEqual(work, {"deferred": False, "compiler": True, "prepare": True})

    def test_the_bottom_keeps_release_tooling_on_windows(self):
        work = self.require("windows-latest", CI_COVERAGE="bottom", CI_PR_BASE="main",
                            CI_MODE="tooling", CI_COMPILER="false", CI_REPORTING="false",
                            CI_VSCODE="false", CI_TOOLING='["release"]', RUNNER_OS="Windows")
        self.assertEqual(work, {"deferred": False, "compiler": False, "prepare": True})

    def test_the_bottom_skips_release_preparation_for_macos(self):
        work = self.require("macos-latest", CI_COVERAGE="bottom", CI_PR_BASE="main",
                            CI_MODE="tooling", CI_COMPILER="false", CI_REPORTING="false",
                            CI_VSCODE="false", CI_TOOLING='["release"]')
        self.assertEqual(work, {"deferred": True, "compiler": False, "prepare": False})

    def test_a_tip_cannot_substitute_linux_for_a_required_macos_runner(self):
        with self.assertRaisesRegex(ValueError, "expected macOS"):
            self.require("macos-latest", CI_COVERAGE="cumulative", CI_STACK_BASE="a" * 40)

    def test_a_docs_only_tip_preserves_the_lightweight_jobs(self):
        work = self.require("windows-latest", CI_COVERAGE="cumulative", CI_STACK_BASE="a" * 40, CI_MODE="docs",
                            CI_COMPILER="false", CI_REPORTING="false", CI_VSCODE="false", CI_TOOLING="[]")
        self.assertEqual(work, {"deferred": False, "compiler": False, "prepare": False})

    def test_package_bottom_leaves_windows_to_the_package_workflow(self):
        work = self.require("windows-latest", CI_COVERAGE="bottom", CI_PR_BASE="main", CI_MODE="packages",
                            PACKAGE_SCOPE="changed", CI_COMPILER="false", CI_REPORTING="false",
                            CI_VSCODE="false", CI_TOOLING="[]")
        self.assertEqual(work, {"deferred": False, "compiler": False, "prepare": False})

    def test_package_bottom_macos_wrapper_is_deferred(self):
        work = self.require("macos-latest", CI_COVERAGE="bottom", CI_PR_BASE="main", CI_MODE="packages",
                            PACKAGE_SCOPE="all", CI_COMPILER="false", CI_REPORTING="false",
                            CI_VSCODE="false", CI_TOOLING="[]")
        self.assertEqual(work, {"deferred": True, "compiler": False, "prepare": False})

    def test_release_tooling_prepares_a_compiler_without_running_native_tests(self):
        work = self.require("windows-latest", CI_COVERAGE="standard", RUNNER_OS="Windows", CI_MODE="tooling",
                            CI_COMPILER="false", CI_REPORTING="false", CI_VSCODE="false", CI_TOOLING='["release"]')
        self.assertEqual(work, {"deferred": False, "compiler": False, "prepare": True})

    def test_release_tooling_cannot_prepare_a_compiler_in_a_deferred_job(self):
        work = self.require("macos-latest", CI_MODE="tooling", CI_COMPILER="false", CI_REPORTING="false",
                            CI_VSCODE="false", CI_TOOLING='["release"]')
        self.assertEqual(work, {"deferred": True, "compiler": False, "prepare": False})

    def test_missing_coverage_fails_the_protected_job(self):
        with self.assertRaisesRegex(ValueError, "platform coverage"):
            self.require("ubuntu-latest", CI_COVERAGE="")

    def test_main_cannot_defer_platforms(self):
        with self.assertRaisesRegex(ValueError, "pull request"):
            self.require("windows-latest", GITHUB_EVENT_NAME="push")

    def test_lowest_unmerged_cannot_claim_middle_coverage(self):
        with self.assertRaisesRegex(ValueError, "above the trunk"):
            self.require("windows-latest", CI_PR_BASE="main")

    def test_missing_cumulative_base_fails_the_protected_job(self):
        with self.assertRaisesRegex(ValueError, "stack base"):
            self.require("ubuntu-latest", CI_COVERAGE="cumulative")

    def test_unknown_trunk_must_include_packages(self):
        with self.assertRaisesRegex(ValueError, "stack base"):
            self.require("ubuntu-latest", CI_COVERAGE="cumulative", CI_STACK_BASE="0" * 40)

    def test_the_full_fallback_requires_both_workflows(self):
        work = self.require("ubuntu-latest", CI_COVERAGE="cumulative", CI_STACK_BASE="0" * 40, PACKAGE_SCOPE="all")
        self.assertTrue(work["compiler"] and work["prepare"])

    def test_a_middle_job_cannot_claim_cumulative_selection(self):
        with self.assertRaisesRegex(ValueError, "inconsistent stack base"):
            self.require("ubuntu-latest", CI_STACK_BASE="b" * 40)


class MergePoint(unittest.TestCase):
    def setUp(self):
        repo = {"full_name": "owner/repo"}
        self.pr = {"number": 15, "draft": False, "state": "open",
                   "base": {"ref": "lower", "repo": repo, "sha": "b" * 40},
                   "head": {"ref": "upper", "repo": repo, "sha": "c" * 40}}
        self.run = {"id": 99, "head_sha": "c" * 40, "head_branch": "upper", "status": "completed",
                    "conclusion": "success", "pull_requests": [{"number": 15}], "html_url": "https://example.com/run"}
        self.runs = [self.run]
        self.jobs = [{"name": name, "head_sha": "c" * 40, "conclusion": "success",
                      "steps": [{"name": "Validate cumulative coverage", "conclusion": "success"}]} for name in (
                          "unit + e2e tests (linux)", "platform tests (macos-latest)", "platform tests (windows-latest)")]
        self.jobs.append({"name": "fmt + clippy", "head_sha": "c" * 40, "conclusion": "success"})
        self.pr_lookup = self.enterContext(patch.object(ci_stack, "current_pr", return_value=self.pr))
        self.enterContext(patch.object(ci_stack, "api", side_effect=[{"workflow_runs": self.runs}, {"jobs": self.jobs}]))

    def test_exact_cumulative_run_can_terminate_a_partial_merge(self):
        self.assertIn(f"#15 at {'c' * 40} passed cumulative coverage", ci_stack.merge_point(15))

    def test_standard_coverage_can_end_a_merge_at_the_lowest_layer(self):
        self.pr["base"]["ref"] = "main"
        for job in self.jobs[:3]:
            job["steps"][0]["name"] = "Validate standard coverage"
        self.assertIn("passed standard coverage", ci_stack.merge_point(15))

    def test_the_bottom_with_deferred_macos_cannot_end_a_merge(self):
        self.pr["base"]["ref"] = "main"
        for job in self.jobs[:3]:
            job["steps"][0]["name"] = "Validate bottom coverage"
        with self.assertRaisesRegex(ValueError, "needs standard coverage.*gh run rerun 99"):
            ci_stack.merge_point(15)

    def test_four_green_jobs_with_an_intermediate_decision_need_a_full_rerun(self):
        self.jobs[1]["steps"][0]["name"] = "Validate middle coverage"
        with self.assertRaisesRegex(ValueError, "gh run rerun 99"):
            ci_stack.merge_point(15)

    def test_missing_coverage_marker_cannot_authorize_a_merge(self):
        self.jobs[0]["steps"] = []
        with self.assertRaisesRegex(ValueError, "needs cumulative"):
            ci_stack.merge_point(15)

    def test_a_different_pr_on_the_same_head_is_not_evidence(self):
        self.run["pull_requests"] = [{"number": 16}]
        with self.assertRaisesRegex(ValueError, "no CI run"):
            ci_stack.merge_point(15)

    def test_a_newer_failed_run_disqualifies_old_results(self):
        self.runs.append({**self.run, "id": 100, "conclusion": "failure"})
        with self.assertRaisesRegex(ValueError, "has not passed"):
            ci_stack.merge_point(15)

    def test_a_skipped_required_job_is_not_success(self):
        self.jobs[-1]["conclusion"] = "skipped"
        with self.assertRaisesRegex(ValueError, "missing required checks"):
            ci_stack.merge_point(15)

    def test_repeated_checks_cannot_replace_another_host(self):
        self.jobs[1] = self.jobs[0]
        with self.assertRaisesRegex(ValueError, "missing required checks"):
            ci_stack.merge_point(15)

    def test_a_job_from_an_old_revision_is_rejected(self):
        self.jobs[2]["head_sha"] = "d" * 40
        with self.assertRaisesRegex(ValueError, "missing required checks"):
            ci_stack.merge_point(15)

    def test_a_rebase_during_verification_stops_the_merge(self):
        changed = copy.deepcopy(self.pr)
        changed["head"]["sha"] = "d" * 40
        self.pr_lookup.side_effect = [self.pr, changed]
        with self.assertRaisesRegex(ValueError, "changed during verification"):
            ci_stack.merge_point(15)
