"""Package selection against Git revisions and locked workspace validation."""

from pathlib import Path
import json
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import scope
import run
import packages


def catalog(web_dependencies=("json",)):
    return {"json": packages.Package("json", Path("json"), ()),
            "web": packages.Package("web", Path("web"), web_dependencies)}


class ClassificationTests(unittest.TestCase):
    def test_json_changes_select_native_tests_and_dependents(self):
        result = scope.classify(["json/src/Json.fai"], catalog(), catalog())
        self.assertTrue(result["validate"])
        self.assertEqual(result["packages"], ["json", "web"])

    def test_web_changes_select_only_web(self):
        result = scope.classify(["web/test/WebSpec.fai"], catalog(), catalog())
        self.assertEqual(result["packages"], ["web"])
        self.assertEqual(result["checks"], ["web"])

    def test_package_integration_metadata_stays_in_the_package_lane(self):
        result = scope.classify(["json/ci.json", "json/examples/Runtime.fai"], catalog(), catalog())
        self.assertEqual(result["packages"], ["json", "web"])

    def test_removed_dependency_edges_still_select_previous_dependents(self):
        result = scope.classify(["json/src/Json.fai"], catalog(()), catalog())
        self.assertEqual(result["packages"], ["json", "web"])

    def test_nested_example_edit_uses_its_own_package_and_development_dependents(self):
        nested = catalog()
        nested["web-examples"] = packages.Package("web-examples", Path("web/examples"), ("web",))
        nested["web"] = packages.Package("web", Path("web"), ("json",), development=("web-examples",))
        result = scope.classify(["web/examples/App.fai"], nested, nested)
        self.assertEqual(result["packages"], ["web", "web-examples"])

    def test_workspace_manifest_without_snapshots_selects_all_packages_without_rust(self):
        result = scope.classify(["fai.toml"], catalog(), catalog())
        self.assertEqual(result["packages"], ["json", "web"])
        self.assertEqual(result["reasons"], ["package workspace: fai.toml"])

    def test_workspace_lock_without_snapshots_selects_all_packages_without_rust(self):
        result = scope.classify(["fai.lock"], catalog(), catalog())
        self.assertEqual(result["packages"], ["json", "web"])

    def test_new_package_without_snapshots_conservatively_keeps_the_package_lane(self):
        current = {**catalog(), "encoding": packages.Package("encoding", Path("encoding"), ())}
        result = scope.classify(["encoding/fai.toml", "encoding/src/Hex.fai", "fai.toml", "fai.lock"], current, catalog())
        self.assertEqual(result["packages"], ["encoding", "json", "web"])

    def test_workspace_removal_selects_only_surviving_packages(self):
        current = {"web": catalog(())["web"]}
        result = scope.classify(["fai.toml", "json/fai.toml"], current, catalog())
        self.assertEqual(result["packages"], ["web"])

    def test_empty_workspace_metadata_still_requires_package_validation(self):
        result = scope.classify(["fai.toml", "fai.lock"], {}, catalog())
        self.assertTrue(result["validate"])
        self.assertEqual(result["packages"], [])

    def test_removed_package_selects_remaining_previous_dependents(self):
        current = {"web": catalog(())["web"]}
        result = scope.classify(["json/src/Json.fai"], current, catalog())
        self.assertEqual(result["packages"], ["web"])

    def test_stack_diff_uses_immediate_base_instead_of_main(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root, stderr=subprocess.DEVNULL).decode().strip()

            git("init", "-b", "base")
            git("config", "user.email", "test@example.invalid")
            git("config", "user.name", "Test")
            for name, package in catalog().items():
                directory = root / "packages" / name
                directory.mkdir(parents=True)
                dependencies = "\n".join(f'{dependency} = {{path = "../{dependency}"}}' for dependency in package.dependencies)
                (directory / packages.MANIFEST).write_text(f'manifest-version = 1\n[package]\nname = "{name}"\nversion = "0.1.0"\n[dependencies]\n{dependencies}\n')
                (directory / "Code.fai").write_text("module Code\n")
            (root / "compiler.rs").write_text("old")
            git("add", ".")
            git("commit", "-m", "base")
            base = git("rev-parse", "HEAD")
            git("switch", "-c", "compiler-change")
            (root / "compiler.rs").write_text("new")
            git("commit", "-am", "compiler")
            immediate = git("rev-parse", "HEAD")
            git("switch", "-c", "package-change")
            (root / "packages/web/Code.fai").write_text("module Changed\n")
            git("commit", "-am", "package")
            result = scope.scope(root / "packages", immediate)
            self.assertEqual(result["packages"], ["web"])
            self.assertEqual(scope.scope(root / "packages", base), result)

    def test_committed_integration_manifest_edit_uses_package_lane(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root, stderr=subprocess.DEVNULL).decode().strip()

            git("init", "-b", "main")
            git("config", "user.email", "test@example.invalid")
            git("config", "user.name", "Test")
            directory = root / "packages/example"
            directory.mkdir(parents=True)
            manifest = {"schemaVersion": 1}
            (directory / packages.MANIFEST).write_text('manifest-version = 1\n[package]\nname = "example"\nversion = "0.1.0"\n')
            (directory / packages.LEGACY_MANIFEST).write_text(json.dumps(manifest))
            git("add", ".")
            git("commit", "-m", "Add package")
            base = git("rev-parse", "HEAD")
            (directory / "Run.fai").write_text("module Run\n")
            manifest["integrations"] = [{"name": "runtime", "entry": "Run.fai", "stdoutLines": ["passed"]}]
            (directory / packages.LEGACY_MANIFEST).write_text(json.dumps(manifest))
            git("add", ".")
            git("commit", "-m", "Add integration entrypoint")
            result = scope.scope(root / "packages", base)
            self.assertEqual((result["packages"], result["reasons"]),
                             (["example"], ["integrations: example", "local: example", "production: example"]))


class WorkspaceMetadataScopeTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.git("init", "-b", "main")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "user.name", "Test")
        for name in ("json", "web"):
            directory = self.root / "packages" / name
            directory.mkdir(parents=True)
            (directory / "fai.toml").write_text(
                f'manifest-version = 1\n[package]\nname = "{name}"\nversion = "0.1.0"\n')
        self.workspace = self.root / "packages/fai.toml"
        self.workspace.write_text('manifest-version = 1\n[workspace]\nmembers = ["json", "web"]\n')
        self.lock = self.root / "packages/fai.lock"
        self.lock.write_text('lock-version = 1\nresolver-version = 1\ncontext = "shared"\n' + "".join(
            f'\n[[packages]]\nid = "{name}"\nversion = "0.1.0"\nmanifest-fingerprint = "original"\n'
            f'[packages.logical]\npath = "{name}"\n[packages.source]\npath = "{name}"\n'
            for name in ("json", "web")) + "".join(
            f'\n[[graphs]]\nid = "{name}-linux"\nroot = "{name}"\ntarget = "x86_64-unknown-linux-gnu"\n'
            f'root-package = "{name}"\ninput-fingerprint = "original"\npackages = ["{name}"]\n'
            'resolved-with = "0.0.1"\n' for name in ("json", "web")))
        self.git("add", ".")
        self.git("commit", "-m", "Add workspace")
        self.base = self.git("rev-parse", "HEAD")

    def git(self, *arguments):
        return subprocess.check_output(["git", *arguments], cwd=self.root,
                                       stderr=subprocess.DEVNULL).decode().strip()

    def classify(self):
        self.git("add", "-A")
        self.git("commit", "-m", "Change workspace metadata")
        return scope.scope(self.root / "packages", self.base)

    def test_committed_lock_comment_needs_only_workspace_validation(self):
        with self.lock.open("a") as output:
            output.write("# Updated graph records\n")
        result = self.classify()
        self.assertEqual((result["validate"], result["packages"]), (True, []))

    def test_committed_lock_graph_edit_selects_only_its_package(self):
        prefix, web = self.lock.read_text().split('id = "web-linux"', 1)
        self.lock.write_text(prefix + 'id = "web-linux"' + web.replace('input-fingerprint = "original"',
                                                                     'input-fingerprint = "changed"'))
        result = self.classify()
        self.assertEqual(result["packages"], ["web"])

    def test_docs_tip_includes_a_lower_package_test(self):
        tests = self.root / "packages/json/tests"
        tests.mkdir()
        (tests / "Case.fai").write_text("module Case\n")
        self.classify()
        predecessor = self.git("rev-parse", "HEAD")
        (self.root / "README.md").write_text("Updated guide")
        self.classify()
        self.assertFalse(scope.scope(self.root / "packages", predecessor)["validate"])
        selected = scope.scope(self.root / "packages", predecessor, stack_base=self.base)
        self.assertTrue(selected["validate"])
        self.assertEqual((selected["checks"], selected["packages"]), (["json"], ["json"]))

    def test_cumulative_selection_preserves_integration_only_work(self):
        (self.root / "packages/json/ci.json").write_text('{"schemaVersion":1}')
        self.classify()
        predecessor = self.git("rev-parse", "HEAD")
        (self.root / "packages/web/Code.fai").write_text("module Web\n")
        self.classify()
        selected = scope.scope(self.root / "packages", predecessor, stack_base=self.base)
        self.assertEqual((selected["checks"], selected["packages"]), (["web"], ["json", "web"]))

    def test_reverted_lock_edit_and_net_edit_both_select_their_graph(self):
        original = self.lock.read_text()
        self.lock.write_text(original.replace('input-fingerprint = "original"', 'input-fingerprint = "lower"', 1))
        self.classify()
        predecessor = self.git("rev-parse", "HEAD")
        prefix, web = original.split('id = "web-linux"', 1)
        self.lock.write_text(prefix + 'id = "web-linux"' + web.replace('input-fingerprint = "original"',
                                                                       'input-fingerprint = "top"'))
        self.classify()
        self.assertEqual(scope.scope(self.root / "packages", self.base)["checks"], ["web"])
        combined = scope.scope(self.root / "packages", predecessor, stack_base=self.base)
        self.assertEqual(combined["checks"], ["json", "web"])

    def test_cumulative_selection_retains_dependency_order(self):
        (self.root / "packages/json/fai.toml").write_text(
            'manifest-version = 1\n[package]\nname = "json"\nversion = "0.1.0"\n'
            '[dependencies]\nweb = {path = "../web"}\n')
        self.classify()
        predecessor = self.git("rev-parse", "HEAD")
        (self.root / "packages/web/Code.fai").write_text("module Web\n")
        self.classify()
        combined = scope.scope(self.root / "packages", predecessor, stack_base=self.base)
        self.assertEqual(combined["checks"], ["web", "json"])

    def test_cumulative_metadata_only_request_still_validates_the_workspace(self):
        self.lock.write_text(self.lock.read_text() + "\n# Comment\n")
        self.classify()
        predecessor = self.git("rev-parse", "HEAD")
        (self.root / "README.md").write_text("Updated guide")
        self.classify()
        selected = scope.scope(self.root / "packages", predecessor, stack_base=self.base)
        self.assertEqual((selected["validate"], selected["checks"], selected["packages"]), (True, [], []))

    def test_unavailable_stack_base_selects_every_package(self):
        (self.root / "README.md").write_text("Updated guide")
        self.classify()
        selected = scope.scope(self.root / "packages", self.base, stack_base="0" * 40)
        self.assertEqual(selected["checks"], ["json", "web"])

    def test_new_package_registration_does_not_retest_existing_packages(self):
        directory = self.root / "packages/yaml"
        directory.mkdir()
        (directory / "fai.toml").write_text(
            'manifest-version = 1\n[package]\nname = "yaml"\nversion = "0.1.0"\n'
            '[dependencies]\njson = {path = "../json"}\n')
        self.workspace.write_text(
            self.workspace.read_text().replace('["json", "web"]', '["json", "web", "yaml"]')
            + '\n[[overrides]]\nreplace = {git = "https://github.com/Krzysztof-Cieslak/fai.git", subdir = "packages/yaml"}\n'
            'with = {path = "yaml"}\n')
        with self.lock.open("a") as output:
            output.write('\n[[packages]]\nid = "yaml"\nversion = "0.1.0"\nmanifest-fingerprint = "new"\n'
                         '[packages.logical]\npath = "yaml"\n[packages.source]\npath = "yaml"\n'
                         '[[graphs]]\nid = "yaml-linux"\nroot = "yaml"\ntarget = "x86_64-unknown-linux-gnu"\n'
                         'root-package = "yaml"\ninput-fingerprint = "new"\npackages = ["yaml", "json"]\n'
                         'resolved-with = "0.0.1"\n[[graphs.edges]]\nfrom = "yaml"\nto = "json"\nalias = "json"\nkind = "normal"\n')
        result = self.classify()
        self.assertEqual(result["packages"], ["yaml"])

    def test_workspace_override_edit_selects_every_package(self):
        with self.workspace.open("a") as output:
            output.write('\n[[overrides]]\nreplace = {git = "https://example.invalid/repo", subdir = "lib"}\nwith = {path = "json"}\n')
        result = self.classify()
        self.assertEqual(result["packages"], ["json", "web"])

    def test_deleting_workspace_metadata_keeps_package_checks(self):
        self.workspace.unlink()
        self.lock.unlink()
        result = self.classify()
        self.assertEqual(result["packages"], ["json", "web"])

    def test_invalid_workspace_toml_fails_selection(self):
        self.workspace.write_text('manifest-version = [\n')
        with self.assertRaises(ValueError):
            self.classify()

    def test_invalid_lock_toml_fails_selection(self):
        self.lock.write_text('lock-version = [\n')
        with self.assertRaises(ValueError):
            self.classify()

    def test_committed_root_guides_stay_lightweight(self):
        (self.root / "README.md").write_text("Guide\n")
        (self.root / "AGENTS.md").write_text("Agent guide\n")
        (self.root / "llms.txt").write_text("Language guide\n")
        result = self.classify()
        self.assertFalse(result["validate"])

    def test_committed_package_readme_stays_lightweight(self):
        (self.root / "packages/json/README.md").write_text("JSON guide\n")
        result = self.classify()
        self.assertFalse(result["validate"])

    def test_committed_integration_metadata_skips_contract_checks(self):
        (self.root / "packages/json/ci.json").write_text('{"schemaVersion":1,"integrations":[]}')
        result = self.classify()
        self.assertEqual((result["packages"], result["checks"]), (["json"], []))

    def test_rename_between_packages_selects_both(self):
        source = self.workspace.parent / "json/input.txt"
        source.write_text("fixture")
        self.base = self.commit()
        source.rename(self.workspace.parent / "web/fixture.txt")
        self.assertEqual(self.classify()["packages"], ["json", "web"])

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-m", "Add fixture")
        return self.git("rev-parse", "HEAD")


class PackageWorkspaceValidationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.workspace = self.root / "packages"
        self.workspace.mkdir()

    def test_versioned_workspace_uses_prepared_compiler_and_locked_resolution(self):
        (self.workspace / "fai.toml").write_text('manifest-version = 1\n[workspace]\nmembers = []\n')
        with mock.patch.object(subprocess, "run") as command:
            run.validate_workspace(self.workspace, "published-fai")
        command.assert_called_once_with(["published-fai", "resolve", "--locked"], cwd=self.workspace, check=True)

    def test_compiler_rejecting_metadata_fails_validation(self):
        (self.workspace / "fai.toml").write_text('manifest-version = 1\n[workspace]\nmembers = []\n')
        with mock.patch.object(subprocess, "run", side_effect=subprocess.CalledProcessError(1, ["fai"])):
            with self.assertRaises(subprocess.CalledProcessError):
                run.validate_workspace(self.workspace, "fai")

    def test_workspace_lock_without_manifest_fails_validation(self):
        (self.workspace / "fai.lock").write_text('lock-version = 1\n')
        with mock.patch.object(subprocess, "run") as command:
            with self.assertRaisesRegex(packages.PackageError, "lock.*manifest"):
                run.validate_workspace(self.workspace, "fai")
        command.assert_not_called()

    def test_legacy_package_tree_needs_no_workspace_lock(self):
        with mock.patch.object(subprocess, "run") as command:
            run.validate_workspace(self.workspace, "fai")
        command.assert_not_called()
