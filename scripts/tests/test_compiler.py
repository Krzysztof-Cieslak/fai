"""Compiler cache invariants; these tests need neither Rust nor a Fai binary."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import compiler

HOST = ("x86_64-unknown-linux-gnu", "test-host")


class CompilerTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name) / "source"
        (self.root / "scripts").mkdir(parents=True)
        (self.root / "crates/tool/src").mkdir(parents=True)
        (self.root / "packages/json").mkdir(parents=True)
        self.write("Cargo.toml", "workspace")
        self.write("crates/tool/src/lib.rs", "compiler")
        self.write("packages/json/Json.fai", "module Json")
        self.write("scripts/compiler.py", "bootstrap")
        for name in ("fai.toml", "fai.lock", "bench/QueryWork.fai", "src/Main.fai"):
            self.write(f"compiler/{name}", "input")
        self.write("scripts/compiler-inputs.json", json.dumps({
            "schemaVersion": 1, "selfHosted": True,
            "files": ["Cargo.toml", "scripts/compiler-inputs.json", "scripts/compiler.py"],
            "trees": ["crates", "std", ".cargo"],
            "ignoredDirectories": ["target", "__pycache__"],
            "ignoredSuffixes": [".snap.new", ".pyc"],
        }))
        self.cache = Path(self.temporary.name) / "cache"

    def write(self, name, value):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value)

    def identity(self, environment=None, profile=compiler.PROFILE):
        return compiler.identity(self.root, {} if environment is None else environment, HOST, profile)

    def test_old_manifest_cannot_start_a_rust_compiler_build(self):
        self.write("scripts/compiler-inputs.json", '{"schemaVersion":1,"files":[],"trees":[]}')
        with patch.object(compiler, "host", return_value=HOST), patch.object(subprocess, "run") as run:
            with self.assertRaisesRegex(compiler.BundleError, "self-hosted"):
                compiler.ensure(self.root, self.cache, offline=True)
        run.assert_not_called()

    def test_package_edits_do_not_change_compiler_key(self):
        before = self.identity()
        self.write("packages/json/Json.fai", "changed library")
        self.assertEqual(before, self.identity())

    def test_profiles_have_separate_bundle_identities(self):
        default = self.identity()
        ci = self.identity(profile="ci")
        self.assertEqual(default["sourceId"], ci["sourceId"])
        self.assertEqual(default["profile"], "package-dev")
        self.assertEqual(ci["profile"], "ci")
        self.assertNotEqual(default["key"], ci["key"])

    def test_unsupported_bundle_profile_is_rejected(self):
        with self.assertRaisesRegex(compiler.BundleError, "unsupported.*profile"):
            self.identity(profile="release")

    def test_package_integration_metadata_does_not_change_compiler_key(self):
        before = self.identity()
        self.write("packages/json/ci.json", json.dumps({"schemaVersion": 1, "name": "json", "dependencies": [],
                   "integrations": [{"name": "runtime", "entry": "examples/Runtime.fai"}]}))
        self.assertEqual(before, self.identity())

    def test_report_presentation_does_not_change_compiler_key(self):
        before = self.identity()
        self.write("scripts/performance_report/__init__.py", "new report wording")
        self.write("scripts/performance_report/tests/fixtures/normal.json", "{}")
        self.assertEqual(before, self.identity())

    def test_editor_changes_do_not_change_compiler_key(self):
        before = self.identity()
        self.write("editors/vscode/src/extension.ts", "export const version = 1;")
        self.assertEqual(before, self.identity())

    def test_tooling_edits_change_compiler_key(self):
        before = self.identity()
        self.write("crates/tool/src/lib.rs", "changed compiler")
        self.assertNotEqual(before["key"], self.identity()["key"])

    def test_new_source_changes_compiler_key(self):
        before = self.identity()
        self.write("crates/tool/src/new.rs", "new module")
        self.assertNotEqual(before["key"], self.identity()["key"])

    def test_removed_source_changes_compiler_key(self):
        before = self.identity()
        (self.root / "crates/tool/src/lib.rs").unlink()
        self.assertNotEqual(before["key"], self.identity()["key"])

    def test_embedded_standard_library_changes_compiler_key(self):
        before = self.identity()
        self.write("std/Prelude.fai", "module Prelude")
        self.assertNotEqual(before["key"], self.identity()["key"])

    def test_cargo_configuration_changes_compiler_key(self):
        before = self.identity()
        self.write(".cargo/config.toml", "[build]\nrustflags = []")
        self.assertNotEqual(before["key"], self.identity()["key"])

    def test_build_outputs_do_not_change_compiler_key(self):
        before = self.identity()
        self.write("crates/tool/target/generated.rs", "generated")
        self.write("crates/tool/src/failure.snap.new", "pending snapshot")
        self.assertEqual(before, self.identity())

    def test_build_flags_change_compiler_key(self):
        self.assertNotEqual(self.identity()["key"], self.identity({"RUSTFLAGS": "-C target-cpu=native"})["key"])

    def test_cache_location_does_not_change_compiler_key(self):
        self.assertEqual(self.identity(), self.identity({"FAI_COMPILER_CACHE": "/elsewhere"}))

    def test_cargo_output_directory_does_not_change_compiler_key(self):
        self.assertEqual(self.identity(), self.identity({"CARGO_TARGET_DIR": "/shared/build-output"}))

    def test_host_target_changes_compiler_key(self):
        other = compiler.identity(self.root, {}, ("aarch64-apple-darwin", "macos-aarch64-26.5"))
        self.assertEqual(self.identity()["sourceId"], other["sourceId"])
        self.assertNotEqual(self.identity()["key"], other["key"])

    def test_linux_compatibility_uses_running_libc_not_python_baseline(self):
        with patch.object(compiler.platform, "system", return_value="Linux"), patch.object(compiler.platform, "machine", return_value="x86_64"), patch.object(compiler.platform, "libc_ver", return_value=("glibc", "2.17")), patch.object(compiler.os, "confstr", return_value="glibc 2.39", create=True):
            self.assertEqual(compiler.host(), ("x86_64-unknown-linux-gnu", "linux-x86_64-glibc-2.39"))

    def test_no_build_does_not_invoke_cargo_on_a_miss(self):
        with patch.dict("os.environ", {}, clear=True), patch.object(compiler, "host", return_value=HOST), patch.object(compiler, "build", side_effect=AssertionError("unexpected build")):
            with self.assertRaisesRegex(compiler.BundleError, "no compiler bundle"):
                compiler.ensure(self.root, self.cache, offline=True, no_build=True)

    def test_same_checkout_at_another_path_has_same_key(self):
        import shutil
        destination = Path(self.temporary.name) / "another"
        shutil.copytree(self.root, destination)
        self.assertEqual(self.identity(), compiler.identity(destination, {}, HOST))

    def test_changed_inputs_prevent_a_build_with_stale_identity(self):
        expected = self.identity(profile="ci")
        self.write("compiler/src/Main.fai", "changed compiler")
        with (patch.dict("os.environ", {}, clear=True), patch.object(compiler, "host", return_value=HOST),
              patch("self_hosted.native_graph"), patch("self_hosted.producer") as producer):
            with self.assertRaisesRegex(compiler.BundleError, "inputs changed"):
                compiler.build(self.cache, expected, self.root)
        producer.assert_not_called()

    def test_cross_compilation_fails_before_cargo(self):
        with (patch.dict("os.environ", {"CARGO_BUILD_TARGET": "aarch64-apple-darwin"}, clear=True),
              patch.object(subprocess, "run", side_effect=AssertionError("unexpected build"))):
            with self.assertRaisesRegex(compiler.BundleError, "native target"):
                compiler.build(self.cache, self.identity(), self.root)

    def test_pack_rejects_a_standalone_executable(self):
        binary = self.root / "fai"
        binary.write_bytes(b"standalone")
        archive = self.root / "compiler.zip"
        with self.assertRaisesRegex(compiler.BundleError, "complete self-hosted"):
            compiler.pack(binary, archive)
        self.assertFalse(archive.exists())

    def test_archive_path_traversal_is_rejected(self):
        archive = Path(self.temporary.name) / "bad.zip"
        with zipfile.ZipFile(archive, "w") as zipped:
            zipped.writestr("../escaped", "bad")
        with self.assertRaisesRegex(compiler.BundleError, "unsafe"):
            compiler.restore(archive, self.cache, self.identity())
        self.assertFalse((self.cache.parent / "escaped").exists())

    def producer(self, **changes):
        return {"conclusion": "success", "path": ".github/workflows/ci.yml", "event": "push",
                "head_branch": "main", "head_sha": "abc", "head_repository": {"id": 1}, **changes}

    def test_successful_default_branch_producer_is_accepted(self):
        self.assertTrue(compiler.acceptable_producer(self.producer(), {"id": 1, "default_branch": "main"}, self.root))

    def test_failed_producer_is_rejected(self):
        self.assertFalse(compiler.acceptable_producer(self.producer(conclusion="failure"), {"id": 1, "default_branch": "main"}, self.root))

    def test_unrelated_pr_producer_is_rejected(self):
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 1)):
            self.assertFalse(compiler.acceptable_producer(self.producer(event="pull_request"), {"id": 1, "default_branch": "main"}, self.root))

    def test_stack_ancestor_producer_is_accepted(self):
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0)):
            self.assertTrue(compiler.acceptable_producer(self.producer(event="pull_request"), {"id": 1, "default_branch": "main"}, self.root))

    def test_main_push_does_not_consume_pr_producers(self):
        with patch.object(subprocess, "run", side_effect=AssertionError("should not inspect PR ancestry")):
            self.assertFalse(compiler.acceptable_producer(self.producer(event="pull_request"), {"id": 1, "default_branch": "main"}, self.root, event="push"))


if __name__ == "__main__":
    unittest.main()
