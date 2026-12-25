"""Rust cache health reporting and assertion-enabled CI build configuration."""

from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import ci_rust
import ci_tests


ROOT = Path(__file__).resolve().parents[2]


class ComparisonSourceTests(unittest.TestCase):
    def test_only_the_pinned_peer_inputs_are_requested(self):
        pin = json.loads((ROOT / "benchmarks/peers/rust.json").read_bytes())
        with mock.patch.object(sys, "argv", ["ci_rust.py", "peer-sources"]), \
                mock.patch.object(subprocess, "run") as invoke:
            ci_rust.main()
        invoke.assert_called_once_with(
            ["git", "--no-replace-objects", "archive", pin["revision"], "--", *pin["files"]],
            cwd=ROOT, stdout=subprocess.DEVNULL, check=True)

    def test_branch_names_cannot_replace_the_pinned_revision(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        pin = root / "benchmarks/peers/rust.json"
        pin.parent.mkdir(parents=True)
        pin.write_text(json.dumps({"revision": "main", "files": {"name": "digest"}}))
        with mock.patch.object(subprocess, "run") as invoke, self.assertRaisesRegex(ValueError, "revision"):
            ci_rust.peer_sources(root)
        invoke.assert_not_called()


class CacheInventoryTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.target = Path(self.temporary.name) / "target"

    def write(self, name, content):
        path = self.target / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
        return path

    def test_missing_cache_has_no_compiled_artifacts(self):
        self.assertEqual(ci_rust.inventory(self.target), {"artifacts": 0, "bytes": 0})

    def test_metadata_only_cache_does_not_count_as_compiled_reuse(self):
        self.write(".rustc_info.json", b"{}")
        self.write("debug/.fingerprint/dependency/lib-dependency", b"marker")
        self.assertEqual(ci_rust.inventory(self.target), {"artifacts": 0, "bytes": 0})

    def test_libraries_and_check_metadata_are_counted_across_profiles(self):
        self.write("ci/deps/libdependency.rlib", b"123")
        self.write("debug/deps/libother.rmeta", b"45")
        self.write("x86_64-pc-windows-msvc/release/deps/libnative.rlib", b"6")
        self.assertEqual(ci_rust.inventory(self.target), {"artifacts": 3, "bytes": 6})

    def test_empty_artifact_is_not_usable(self):
        self.write("ci/deps/libdependency.rlib", b"")
        self.assertEqual(ci_rust.inventory(self.target), {"artifacts": 0, "bytes": 0})

    def test_libraries_outside_dependency_directories_are_not_counted(self):
        self.write("ci/libdependency.rlib", b"123")
        self.assertEqual(ci_rust.inventory(self.target), {"artifacts": 0, "bytes": 0})

    def test_directories_with_library_suffixes_are_not_counted(self):
        (self.target / "ci/deps/not-a-library.rlib").mkdir(parents=True)
        self.assertEqual(ci_rust.inventory(self.target), {"artifacts": 0, "bytes": 0})

    @unittest.skipIf(os.name == "nt", "Windows symlinks need developer privileges")
    def test_symlinks_do_not_count_external_artifacts(self):
        external = Path(self.temporary.name) / "outside.rlib"
        external.write_bytes(b"external")
        link = self.target / "ci/deps/libexternal.rlib"
        link.parent.mkdir(parents=True)
        link.symlink_to(external)
        self.assertEqual(ci_rust.inventory(self.target), {"artifacts": 0, "bytes": 0})

    def report(self, stage, hit):
        output = io.StringIO()
        with redirect_stdout(output), mock.patch.object(ci_rust.ci, "summary") as summary:
            result = ci_rust.report(self.target, stage, hit)
        return result, output.getvalue(), summary.call_args.args[0]

    def test_empty_exact_hit_warns_but_does_not_block_rebuilding(self):
        result, output, summary = self.report("restored", "true")
        self.assertEqual(result, {"artifacts": 0, "bytes": 0})
        self.assertIn("::warning::", output)
        self.assertIn("Exact cache hit: **yes**", summary)
        self.assertEqual(json.loads(output.splitlines()[0])["stage"], "restored")

    def test_empty_cache_miss_is_normal(self):
        _, output, summary = self.report("restored", "false")
        self.assertNotIn("::warning::", output)
        self.assertIn("Exact cache hit: **no**", summary)

    def test_populated_exact_hit_reports_usable_bytes(self):
        self.write("ci/deps/libdependency.rlib", b"123")
        result, output, summary = self.report("restored", "true")
        self.assertEqual(result, {"artifacts": 1, "bytes": 3})
        self.assertNotIn("::warning::", output)
        self.assertIn("Compiled libraries: **1**", summary)

    def test_post_build_inventory_does_not_claim_a_restored_hit(self):
        self.write("ci/deps/libdependency.rlib", b"123")
        _, output, summary = self.report("built", "false")
        self.assertIn("Rust artifacts: built", summary)
        self.assertNotIn("Exact cache hit", summary)
        self.assertIsNone(json.loads(output.splitlines()[0])["cacheHit"])


class NativeTestKeyTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        self.write("crates/example/tests/lib.rs")
        self.write("compiler/src/Main.fai")
        self.write("samples/Example.fai")
        self.write("bootstrap/producer.json")
        self.write(".config/nextest.toml")
        self.key = ci_rust.test_key(self.root, "native", ["tools"])

    def write(self, name, value="original"):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value)
        subprocess.run(["git", "add", "--", name], cwd=self.root, check=True)

    def test_a_fai_compiler_edit_reuses_native_tests(self):
        self.write("compiler/src/Main.fai", "changed")
        self.assertEqual(self.key, ci_rust.test_key(self.root, "native", ["tools"]))

    def test_a_new_native_test_invalidates_the_archive(self):
        self.write("crates/example/tests/new.rs")
        self.assertNotEqual(self.key, ci_rust.test_key(self.root, "native", ["tools"]))

    def test_an_embedded_sample_invalidates_the_archive(self):
        self.write("samples/Example.fai", "new fixture")
        self.assertNotEqual(self.key, ci_rust.test_key(self.root, "native", ["tools"]))

    def test_a_bootstrap_fixture_invalidates_the_archive(self):
        self.write("bootstrap/producer.json", "different producer")
        self.assertNotEqual(self.key, ci_rust.test_key(self.root, "native", ["tools"]))

    def test_a_policy_change_invalidates_the_archive(self):
        self.write(".config/nextest.toml", "different policy")
        self.assertNotEqual(self.key, ci_rust.test_key(self.root, "native", ["tools"]))

    def test_a_native_input_change_invalidates_the_archive(self):
        self.assertNotEqual(self.key, ci_rust.test_key(self.root, "other", ["tools"]))

    def test_a_tool_change_invalidates_the_archive(self):
        self.assertNotEqual(self.key, ci_rust.test_key(self.root, "native", ["new tools"]))

    def test_a_different_checkout_root_invalidates_absolute_paths(self):
        with mock.patch.object(ci_rust.subprocess, "check_output", return_value=b""):
            self.assertNotEqual(ci_rust.test_key(self.root, "native", ["tools"]),
                                ci_rust.test_key(self.root / "copy", "native", ["tools"]))


class CiBuildConfigurationTests(unittest.TestCase):
    def test_optimized_profile_keeps_assertions_and_overflow_checks(self):
        profile = tomllib.loads((ROOT / "Cargo.toml").read_text())["profile"]["ci"]
        self.assertEqual(profile["inherits"], "test")
        self.assertGreater(profile["opt-level"], 0)
        self.assertEqual(profile["debug"], 0)
        self.assertIs(profile["debug-assertions"], True)
        self.assertIs(profile["overflow-checks"], True)

    def test_cache_namespace_cannot_restore_legacy_empty_entries(self):
        action = (ROOT / ".github/actions/rust-cache/action.yml").read_text()
        self.assertIn("prefix-key: fai-rust-v1", action)
        self.assertIn("cache-bin: false", action)

    def test_the_platform_matrix_keeps_the_protected_check_names(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("name: ${{ matrix.check }}", workflow)
        self.assertIn("check: unit + e2e tests (linux)", workflow)
        self.assertIn("check: platform tests (macos-latest)", workflow)
        self.assertIn("check: platform tests (windows-latest)", workflow)
        self.assertEqual(workflow.count("run: python -u scripts/ci_tests.py"), 1)
        self.assertEqual(workflow.count("if: ${{ !cancelled() }}"), 3)
        self.assertIn("fail-fast: false", workflow)
        self.assertNotIn("scripts/bootstrap.py", workflow)

    def test_project_edit_properties_use_a_matching_installation_in_both_jobs(self):
        def assert_project_setup(job):
            setup, run = job.split("run: cargo nextest run", 1)
            self.assertIn("FAI_BUILD_PROFILE: ci", setup)
            self.assertIn("uses: ./.github/actions/compiler", setup)
            self.assertIn("--cargo-profile ci --profile proptest", run)
        workflows = ROOT / ".github/workflows"
        assert_project_setup((workflows / "ci.yml").read_text().split("\n  proptest:\n", 1)[1])
        assert_project_setup((workflows / "proptest-nightly.yml").read_text())
        self.assertIn("FAI_BOOTSTRAP_TEST_CLIENT={client}", (ROOT / ".github/actions/compiler/action.yml").read_text())

    def test_native_lint_and_tests_verify_the_workspace(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertEqual(workflow.count("python scripts/compiler.py check-graph"), 2)
        self.assertIn("cargo clippy --all-targets --locked -- -D warnings", workflow)

    def test_both_manual_benchmarks_prepare_the_appropriate_compiler(self):
        workflow = (ROOT / ".github/workflows/bench.yml").read_text()
        self.assertIn("uses: ./.github/actions/compiler", workflow)
        self.assertIn("scripts/qualify_compiler.py benchmark", workflow)
        self.assertIn("scripts/performance.py run", workflow)

    def test_required_workflow_and_compiler_misses_use_shared_cache_action(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        compiler = (ROOT / ".github/actions/compiler/action.yml").read_text()
        self.assertNotIn("uses: Swatinem/rust-cache", workflow + compiler)
        self.assertIn("uses: ./.github/actions/rust-cache", workflow)
        self.assertIn("uses: ./.github/actions/rust-cache", compiler)

    def test_nextest_build_and_run_use_the_same_profile_and_archive(self):
        folder = Path("archive directory")
        with mock.patch.object(ci_tests.cross_os, "cargo_args", return_value=["--package", "fai-runtime"]):
            linux = list(ci_tests.native_tests(True, "client", folder, False))
            cross = list(ci_tests.native_tests(False, "client", folder, False))
        self.assertEqual(linux[0][:8], ["cargo", "nextest", "archive", "--locked", "--cargo-profile", "ci",
                                        "--profile", "unit"])
        self.assertEqual(linux[0][-1], str(folder / "unit.tar.zst"))
        self.assertEqual(linux[1], ["cargo", "nextest", "run", "--profile", "unit", "--archive-file",
                                    linux[0][-1], "--no-tests=fail"])
        self.assertEqual(linux[-2], cross[0])
        self.assertEqual(cross[0][-1], str(folder / "cross-os.tar.zst"))
        self.assertEqual(cross[1], ["cargo", "nextest", "run", "--profile", "cross-os", "--archive-file",
                                    cross[0][-1], "--no-tests=fail"])
        self.assertEqual(linux[2:5], cross[2:5])
        self.assertIn("scripts/host_tools.py", linux[2])
        self.assertEqual(linux[3][-2:], ["--launcher", linux[2][-1]])
        self.assertEqual(linux[4][-2:], ["--launcher", linux[2][-1]])

    def test_release_verification_never_restores_native_test_executables(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        key = workflow.split("- id: test-key\n", 1)[1].split("- id: compiler\n", 1)[0]
        self.assertIn("if: steps.platform.outputs.compiler == 'true' && !inputs.force_full", key)
        self.assertIn("if: steps.test-key.outcome == 'success'", key)
        self.assertIn("key: fai-nextest-v1-${{ runner.os }}-${{ steps.test-key.outputs.key }}", key)
        self.assertNotIn("restore-keys:", key)
        self.assertIn("NATIVE_TESTS_RESTORED: ${{ steps.test-cache.outputs.cache-hit }}", workflow)

    def test_release_checks_rebuild_the_current_sources(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        action = (ROOT / ".github/actions/compiler/action.yml").read_text()
        self.assertIn("fresh: ${{ inputs.force_full || false }}", workflow)
        self.assertIn("lookup-only: ${{ inputs.fresh == 'true' }}", action)
        self.assertIn("if: inputs.fresh != 'true'", action)
        self.assertIn("if: steps.ready.outputs.found != 'true' && inputs.fresh != 'true'", action)
        self.assertIn('compiler.validate(compiler.cache_root() / expected["key"], expected)', action)

    def test_seed_and_native_tools_use_exact_keys_and_separate_directories(self):
        action = (ROOT / ".github/actions/compiler/action.yml").read_text()
        producer = (ROOT / ".github/actions/producer/action.yml").read_text()
        self.assertIn("uses: ./.github/actions/producer", action)
        self.assertIn("steps.key.outputs.nativeKey", action)
        self.assertIn("steps.key.outputs.nativeDir", action)
        self.assertIn("steps.pin.outputs.producerDir", producer)
        self.assertIn("steps.pin.outputs.producerKey", producer)
        self.assertNotIn("restore-keys:", action + producer)
        self.assertLess(producer.index("uses: actions/cache"), producer.index("compiler.py fetch-producer"))
        self.assertIn("uses: ./.github/actions/producer", (ROOT / ".github/workflows/release.yml").read_text())

    def test_nested_producer_cache_saves_after_verification_with_the_original_key_and_path(self):
        producer = (ROOT / ".github/actions/producer/action.yml").read_text()
        before, after = producer.split("run: python -B scripts/compiler.py fetch-producer")
        self.assertIn("id: restore\n      uses: actions/cache/restore@v4", before)
        self.assertIn("uses: actions/cache/save@v4", after)
        self.assertIn("if: steps.restore.outputs.cache-hit != 'true'", after)
        self.assertIn("key: ${{ steps.restore.outputs.cache-primary-key }}", after)
        self.assertIn("path: ${{ steps.pin.outputs.producerDir }}", before)
        self.assertIn("path: ${{ steps.pin.outputs.producerDir }}", after)
        self.assertNotIn("uses: actions/cache@", producer)

    def test_ci_bundle_packaging_uses_the_ci_profile(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("compiler.py pack --profile ci --offline --no-build", workflow)
        self.assertIn("name: ${{ steps.compiler.outputs.artifact }}", workflow)

    def test_partition_and_cross_platform_inventory_run_on_archive_hits(self):
        archives = Path("archives")
        commands = list(ci_tests.native_tests(True, "client", archives, True))
        self.assertIn(["sh", "scripts/check-nextest-partition.sh", "ci", str(archives / "unit.tar.zst")], commands)
        self.assertIn([sys.executable, "scripts/cross_os.py", "verify", "--archives", "archives"], commands)

    def test_network_waits_fail_within_a_bounded_timeout(self):
        config = tomllib.loads((ROOT / ".config/nextest.toml").read_text())
        rule = next(rule for rule in config["profile"]["default"]["overrides"]
                    if rule["filter"] == "package(fai-runtime) & test(reactor::tests::)")
        self.assertEqual(rule["slow-timeout"], {"period": "10s", "terminate-after": 3})
