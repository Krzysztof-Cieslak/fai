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
        self.event.write_text(json.dumps({"pull_request": self.pr}))
        return ci_stack.select(self.root, self.env)

    def cumulative(self):
        selected = self.select()
        self.assertEqual((selected.coverage, selected.stack_base), ("cumulative", "a" * 40))

    def test_push_needs_no_pull_request_or_api(self):
        self.assertEqual(ci_stack.select(self.root, {"GITHUB_EVENT_NAME": "push"}), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_direct_pull_request_uses_its_actual_base(self):
        del self.pr["stack"]
        self.pr["base"]["ref"] = "main"
        self.assertEqual(self.select(), ci_stack.Selection())
        self.lookup.assert_not_called()

    def test_lowest_unmerged_can_have_position_greater_than_one(self):
        self.pr["base"]["ref"] = "main"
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
