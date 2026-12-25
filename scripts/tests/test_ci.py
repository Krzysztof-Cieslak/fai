"""Repository routing and branch protection across the two workflows."""

from contextlib import redirect_stdout
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import ci


class ClassificationTests(unittest.TestCase):
    def compiler_only(self, *paths):
        result = ci.classify(paths)
        self.assertEqual((result["mode"], result["compiler"], result["packages"]), ("compiler", True, "none"))

    def test_runtime_change(self):
        self.compiler_only("crates/fai-runtime/src/lib.rs")

    def test_cargo_lock(self):
        self.compiler_only("Cargo.lock")

    def test_standard_library(self):
        self.compiler_only("std/core/Prelude.fai")

    def test_error_catalogue_is_embedded(self):
        self.compiler_only("docs/ERROR_CODES.md")

    def test_self_hosted_compiler(self):
        self.compiler_only("compiler/src/Main.fai")

    def test_compiler_workflow(self):
        self.compiler_only(".github/workflows/ci.yml")

    def test_compiler_build_tools(self):
        self.compiler_only("scripts/ci.py", "scripts/compiler.py", "bootstrap/producer.json")

    def test_unknown_inputs(self):
        self.compiler_only("new-build-input.txt")

    def test_similar_directory_name(self):
        self.compiler_only("packages-old/json/src/Json.fai")

    def test_docs_do_not_hide_compiler_changes(self):
        self.compiler_only("README.md", "AGENTS.md", "crates/fai-runtime/src/lib.rs")

    def test_docs_are_lightweight(self):
        result = ci.classify(["docs/DEVELOPMENT.md", "README.md", "llms.txt"])
        self.assertEqual((result["mode"], result["compiler"], result["packages"]), ("docs", False, "none"))

    def test_report_presentation_selects_only_python_checks(self):
        result = ci.classify(["scripts/performance_report/__init__.py", "docs/PERFORMANCE_REPORTS.md"])
        self.assertEqual((result["mode"], result["compiler"], result["reporting"], result["packages"]),
                         ("reporting", False, True, "none"))

    def test_report_and_package_edits_select_both_without_rust(self):
        result = ci.classify(["scripts/performance_report/render.py", "packages/json/src/Json.fai"])
        self.assertEqual((result["mode"], result["compiler"], result["reporting"], result["packages"]),
                         ("reporting", False, True, "changed"))

    def test_report_data_edits_still_run_compiler_checks(self):
        result = ci.classify(["benchmarks/src/BenchExport.fai"])
        self.assertTrue(result["compiler"] and result["reporting"])

    def test_package_change_does_not_select_a_source_build(self):
        result = ci.classify(["packages/json/src/Json.fai"])
        self.assertEqual((result["mode"], result["compiler"], result["vscode"], result["packages"]),
                         ("packages", False, False, "changed"))

    def test_package_infrastructure_is_owned_by_the_package_workflow(self):
        result = ci.classify(["packages/ci/compiler.json", "packages/ci/run.py"])
        self.assertEqual((result["mode"], result["packages"]), ("packages", "changed"))

    def test_package_workflow_changes_test_all_packages(self):
        result = ci.classify([".github/workflows/packages.yml", "packages/cli/README.md"])
        self.assertEqual((result["mode"], result["packages"]), ("packages", "all"))

    def test_mixed_change_does_not_expand_package_selection(self):
        result = ci.classify(["packages/fai.lock", "crates/fai-cli/src/lib.rs"])
        self.assertEqual((result["mode"], result["packages"]), ("compiler", "changed"))

    def test_publisher_uses_its_own_tests(self):
        self.assertTrue(ci.classify(["scripts/package_release.py"])["publication"])
        self.assertFalse(ci.classify(["compiler/src/Main.fai"])["publication"])

    def test_unavailable_base_keeps_both_workflows(self):
        result = ci.scope(ci.ROOT, "0" * 40)
        self.assertEqual((result["mode"], result["packages"]), ("compiler", "all"))

    def test_forced_compiler_release_never_schedules_workspace_tests(self):
        output = Path(self.enterContext(tempfile.TemporaryDirectory())) / "output"
        with patch.dict(os.environ, {"GITHUB_OUTPUT": str(output), "GITHUB_STEP_SUMMARY": str(output.with_suffix(".md"))}), \
                patch.object(sys, "argv", ["ci.py", "scope", "--force-full", "--github-output"]), redirect_stdout(io.StringIO()):
            ci.main()
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        self.assertEqual((values["compiler"], values["vscode"], values["packages"]), ("true", "true", "none"))


class GitSelection(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.git("init", "-b", "main")
        self.git("config", "user.name", "CI")
        self.git("config", "user.email", "ci@example.invalid")
        (self.root / "packages").mkdir()
        (self.root / "packages/fai.toml").write_text("malformed workspace")
        self.source = self.root / "compiler.fai"
        self.source.write_text("module Old\n")
        self.base = self.commit()

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, stderr=subprocess.DEVNULL).decode().strip()

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-m", "Change inputs")
        return self.git("rev-parse", "HEAD")

    def test_compiler_scope_ignores_unrelated_invalid_package_metadata(self):
        self.source.write_text("module New\n")
        self.commit()
        self.assertEqual(ci.scope(self.root, self.base)["packages"], "none")

    def test_stack_uses_its_immediate_base(self):
        self.source.write_text("module New\n")
        base = self.commit()
        (self.root / "packages/Case.fai").write_text("module Case\n")
        self.commit()
        self.assertEqual(ci.scope(self.root, base)["mode"], "packages")
        self.assertEqual(ci.scope(self.root, self.base)["mode"], "compiler")

    def test_moves_across_the_boundary_run_both_workflows(self):
        self.source.rename(self.root / "packages/Library.fai")
        self.commit()
        result = ci.scope(self.root, self.base)
        self.assertEqual((result["compiler"], result["packages"]), (True, "changed"))

    def test_package_deletion_is_a_package_change(self):
        (self.root / "packages/fai.toml").unlink()
        self.commit()
        self.assertEqual(ci.scope(self.root, self.base)["mode"], "packages")


class GateTests(unittest.TestCase):
    def test_reporting_mode_cannot_skip_its_checks(self):
        with self.assertRaisesRegex(ValueError, "reporting selection"):
            ci.require("success", "reporting", "false", "false")
        ci.require("success", "reporting", "false", "true")

    def test_classification_failure_cannot_pass_a_required_gate(self):
        with self.assertRaisesRegex(ValueError, "did not succeed"):
            ci.require("failure", "docs", "false")

    def test_skipped_classification_cannot_pass_a_required_gate(self):
        with self.assertRaises(ValueError):
            ci.require("skipped", "docs", "false")

    def test_successful_classification_passes_gate(self):
        ci.require("success", "docs", "false")

    def test_missing_outputs_cannot_pass_a_required_gate(self):
        with self.assertRaisesRegex(ValueError, "classification outputs"):
            ci.require("success", None, None)

    def test_inconsistent_outputs_cannot_pass_a_required_gate(self):
        with self.assertRaisesRegex(ValueError, "classification outputs"):
            ci.require("success", "compiler", "false")

    def test_missing_package_scope_fails_closed(self):
        with self.assertRaisesRegex(ValueError, "package workflow"):
            ci.validated_selection({"SCOPE_RESULT": "success", "CI_MODE": "docs", "CI_COMPILER": "false",
                                    "CI_REPORTING": "false", "CI_VSCODE": "false", "CI_TOOLING": "[]"})


class WorkflowTests(unittest.TestCase):
    def setUp(self):
        workflows = ci.ROOT / ".github/workflows"
        self.ci = (workflows / "ci.yml").read_text()
        self.packages = (workflows / "packages.yml").read_text()

    def test_router_only_calls_the_package_workflow_when_selected(self):
        self.assertIn("if: needs.changes.outputs.packages != 'none'\n    uses: ./.github/workflows/packages.yml", self.ci)
        self.assertIn("check_all: ${{ needs.changes.outputs.packages == 'all' }}", self.ci)
        self.assertIn("workflow_call:", self.packages)
        self.assertNotIn("CI_PACKAGE_CHECKS", self.ci)
        self.assertNotIn("packages/ci/run.py", self.ci)

    def test_package_jobs_cannot_build_or_restore_a_checkout_compiler(self):
        self.assertNotRegex(self.packages, r"(?i)cargo|rustup|rust-cache|scripts/compiler|actions/compiler|bootstrap|download-artifact")
        self.assertIn("hashFiles('packages/ci/compiler.json')", self.packages)
        self.assertLess(self.packages.index("uses: actions/cache@"), self.packages.index("packages/ci/install.py"))
        self.assertLess(self.packages.index("packages/ci/install.py"), self.packages.index("packages/ci/run.py"))
        self.assertNotIn("restore-keys:", self.packages)

    def test_package_matrix_defers_only_macos_at_the_bottom_and_both_platforms_in_the_middle(self):
        matrix = self.packages.split("matrix:", 1)[1].split("runs-on:", 1)[0]
        self.assertIn(
            """fromJSON(inputs.coverage == 'middle' && '["ubuntu-latest"]' || """
            """inputs.coverage == 'bottom' && '["ubuntu-latest","windows-latest"]' || """
            """'["ubuntu-latest","macos-latest","windows-latest"]')""",
            " ".join(matrix.split()))
        self.assertIn("runs-on: ${{ matrix.os }}", self.packages)

    def test_both_workflows_share_the_platform_decision_and_cumulative_base(self):
        self.assertIn("python scripts/ci.py scope --github-output --stack", self.ci)
        self.assertIn("coverage: ${{ steps.scope.outputs.coverage }}", self.ci)
        self.assertIn("CI_PR_BASE: ${{ github.event.pull_request.base.ref }}", self.ci)
        self.assertIn("stack_base: ${{ steps.scope.outputs.stack_base }}", self.ci)
        self.assertIn("coverage: ${{ needs.changes.outputs.coverage }}", self.ci)
        self.assertIn("stack_base: ${{ needs.changes.outputs.stack_base }}", self.ci)
        self.assertIn("STACK_BASE: ${{ inputs.stack_base }}", self.packages)
        self.assertIn("coverage:\n        type: string\n        default: standard", self.packages)
        # Changelog validation and the per-layer package comparison keep their original base.
        for workflow in (self.ci, self.packages):
            self.assertIn("CHANGE_BASE: ${{ github.event.pull_request.base.sha || github.event.before }}", workflow)

    def test_deferred_wrappers_validate_coverage_without_repeating_linux_suites(self):
        jobs = self.ci.split("\n  test:\n", 1)[1].split("\n  shared-rc-miri:", 1)[0]
        runner = jobs.split("runs-on:", 1)[1].split("env: *selection", 1)[0]
        self.assertIn("needs.changes.outputs.coverage == 'middle'", runner)
        self.assertIn("(needs.changes.outputs.coverage == 'bottom' && matrix.os == 'macos-latest')", runner)
        self.assertIn("&& 'ubuntu-latest' || matrix.os", runner)
        self.assertIn("name: Validate ${{ needs.changes.outputs.coverage }} coverage", jobs)
        self.assertIn("run: python scripts/ci.py require --platform ${{ matrix.os }}", jobs)
        self.assertNotIn("if: env.CI_COMPILER", jobs)
        self.assertIn("steps.platform.outputs.deferred != 'true'", jobs)
        self.assertIn("if: steps.compiler.outcome == 'success'", jobs)
        self.assertIn("if: steps.pack.outcome == 'success'", jobs)
        self.assertEqual(jobs.count("if: always() && steps.platform.outputs.compiler == 'true'"), 4)

    def test_stack_lookup_has_read_only_access_in_the_selector(self):
        self.assertIn("pull-requests: read", self.ci.split("\n  changes:", 1)[1].split("\n  packages:", 1)[0])
        self.assertEqual(self.ci.count("pull-requests:"), 1)
        release = (ci.ROOT / ".github/workflows/release.yml").read_text()
        verify = release.split("\n  verify:", 1)[1].split("\n  build:", 1)[0]
        self.assertIn("pull-requests: read", verify)
        self.assertIn("force_full: true", verify)

    def test_compiler_builds_exclude_the_package_workspace(self):
        compiler_checkout = self.ci.split("with: &checkout", 1)[1].split("- uses:", 1)[0]
        self.assertIn("!/packages/", compiler_checkout)
        platform_jobs = self.ci.split("\n  test:\n", 1)[1].split("\n  shared-rc-miri:", 1)[0]
        self.assertIn("with: *checkout", platform_jobs)

    def test_separate_package_reports_survive_failure(self):
        self.assertIn("- name: Package test summary\n        if: always()", self.packages)
        self.assertIn("if: always()\n        with:\n          name: junit-report-packages-", self.packages)
        self.assertIn("path: ${{ runner.temp }}/fai-junit/*.xml", self.packages)

    def gate(self, mode, result, lint="success", selection="success"):
        gate = self.ci.split("\n  checks:\n")[1].split("\n  lint:\n")[0]
        self.assertIn("name: fmt + clippy", gate)
        self.assertIn("needs: [changes, lint, packages]", gate)
        self.assertIn("RESULT: ${{ needs.packages.result }}", gate)
        script = textwrap.dedent(gate.split("run: |\n")[1])
        return subprocess.run(["bash", "-ec", script], capture_output=True,
                              env={**os.environ, "SELECTION": selection, "LINT": lint,
                                   "PACKAGES": mode, "RESULT": result}).returncode

    def test_compiler_only_accepts_a_skipped_package_workflow(self):
        self.assertEqual(self.gate("none", "skipped"), 0)

    def test_successful_selected_packages_pass(self):
        self.assertEqual(self.gate("changed", "success"), 0)

    def test_selected_package_failure_blocks_merge(self):
        self.assertNotEqual(self.gate("changed", "failure"), 0)

    def test_skipped_selected_packages_block_merge(self):
        self.assertNotEqual(self.gate("all", "skipped"), 0)

    def test_missing_package_decision_blocks_merge(self):
        self.assertNotEqual(self.gate("", "skipped"), 0)

    def test_failed_lint_blocks_merge(self):
        self.assertNotEqual(self.gate("changed", "success", lint="failure"), 0)

    def test_failed_routing_blocks_merge(self):
        self.assertNotEqual(self.gate("none", "skipped", selection="failure"), 0)
