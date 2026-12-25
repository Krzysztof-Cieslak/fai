"""The compiler producer, native dependencies and every installed component are checked."""

from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_verify as verify
import compiler
import compiler_tests
import qualify_compiler
import release
import self_hosted

HOST = "x86_64-unknown-linux-gnu"


class ProducerTests(unittest.TestCase):
    def test_immutable_release_covers_every_native_build_target(self):
        targets = {row["target"] for row in release.config()["targets"]}
        pin = compiler.ROOT / "bootstrap/producer.json"
        self.assertEqual(compiler.file_digest(pin), self_hosted.PRODUCER)
        release_info = json.loads(pin.read_bytes())
        release.validate_manifest(release_info)
        self.assertEqual(release_info["commit"], "d5b5cbf67953dac979282a72106dc29959e0a558")
        self.assertEqual(release_info["targets"].keys(), targets)
        self.assertEqual(self_hosted.pinned(compiler.ROOT, HOST)["buildInfo"]["version"], "0.3.0-alpha")

    def test_changed_manifest_cannot_authorize_a_different_executable(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "bootstrap").mkdir()
        (root / "bootstrap/producer.json").write_text("{}")
        with self.assertRaisesRegex(compiler.BundleError, "unexpected bootstrap"):
            self_hosted.pinned(root, HOST)

    def test_unsupported_target_fails_before_any_download(self):
        with patch("urllib.request.urlopen") as download:
            with self.assertRaisesRegex(compiler.BundleError, "no verified"):
                self_hosted.producer(compiler.ROOT, "unsupported", Path("unused"), fetch=True)
        download.assert_not_called()

    def test_local_binary_is_checked_before_execution(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        binary = root / "fai"
        binary.write_bytes(b"unknown compiler")
        with patch.dict(os.environ, FAI_BOOTSTRAP_COMPILER=str(binary)), \
                patch("subprocess.check_output") as invoke:
            with self.assertRaisesRegex(compiler.BundleError, "executable checksum"):
                self_hosted.producer(compiler.ROOT, HOST, root)
        invoke.assert_not_called()

    def test_offline_miss_does_not_fetch_a_producer(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        with patch.dict(os.environ, {}, clear=True), patch("urllib.request.urlopen") as download:
            with self.assertRaisesRegex(compiler.BundleError, "fetch-producer"):
                self_hosted.producer(compiler.ROOT, HOST, root)
        download.assert_not_called()

    def test_rejects_corrupt_archive_before_creating_an_executable(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        archive = root / "compiler"
        archive.write_bytes(b"unexpected")
        entry = self_hosted.pinned(compiler.ROOT, HOST)
        with self.assertRaisesRegex(compiler.BundleError, "archive checksum"):
            self_hosted.unpack_producer(archive, root / "kit", entry)
        self.assertFalse((root / "kit").exists())


class NativeTests(unittest.TestCase):
    def test_isolated_verification_keeps_the_selected_adapter_across_cargo_builds(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        adapter = root / "adapter"
        adapter.write_bytes(b"selected")

        def check_frozen(target, revision, seed, graph, tools):
            adapter.write_bytes(b"rebuilt")
            self.assertEqual(tools["fai-clif-adapter"].read_bytes(), b"selected")

        inputs = ("revision", root / "seed", [], {"fai-clif-adapter": adapter})
        with patch.object(qualify_compiler, "OUT", root), \
                patch.object(qualify_compiler, "prepare", return_value=inputs), \
                patch.object(qualify_compiler, "isolated_build", side_effect=check_frozen) as build:
            qualify_compiler.isolated()
        build.assert_called_once()

    def test_all_fai_diagnostic_codes_are_in_the_embedded_catalogue(self):
        text = (compiler.ROOT / "docs/ERROR_CODES.md").read_text(encoding="utf-8")
        headings = re.findall(r"^### (FAI[0-9]{4}) — ", text, re.M)
        self.assertEqual(len(set(headings)), len(headings))
        emitted = {code for path in (compiler.ROOT / "compiler/src").rglob("*.fai")
                   for code in re.findall(r'"(FAI[0-9]{4})"', path.read_text(encoding="utf-8"))}
        self.assertIn("FAI3001", emitted)
        self.assertEqual(emitted - set(headings), set())

    def test_installed_diagnostic_constants_are_in_the_embedded_catalogue(self):
        text = (compiler.ROOT / "docs/ERROR_CODES.md").read_text(encoding="utf-8")
        headings = set(re.findall(r"^### (FAI[0-9]{4}) — ", text, re.M))
        codes = {code for path in (compiler.ROOT / "compiler/host/client").glob("*.fai")
                 for code in re.findall(r'"(FAI[0-9]{4})"', path.read_text(encoding="utf-8"))}
        self.assertTrue({"FAI0008", "FAI0800", "FAI6011"} <= codes)
        self.assertEqual(codes - headings, set())

    def test_reserved_diagnostic_codes_remain_addressable(self):
        text = (compiler.ROOT / "docs/ERROR_CODES.md").read_text(encoding="utf-8")
        headings = set(re.findall(r"^### (FAI[0-9]{4}) — ", text, re.M))
        self.assertTrue({"FAI1030", "FAI2013", "FAI3005", "FAI3009", "FAI7002"} <= headings)

    def test_compiler_cache_tracks_fai_implementation_edits_separately_from_host_sources(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "scripts").mkdir()
        (root / "scripts/compiler-inputs.json").write_text(json.dumps({
            "schemaVersion": 1, "selfHosted": True, "files": ["scripts/compiler-inputs.json"], "trees": [],
        }))
        (root / "compiler/src").mkdir(parents=True)
        (root / "compiler/bench").mkdir()
        for name in ("fai.toml", "fai.lock", "bench/QueryWork.fai", "src/Main.fai"):
            (root / "compiler" / name).write_bytes(b"input")
        before = compiler.identity(root, {}, (HOST, "test"))
        host = compiler.source_id(root)
        (root / "compiler/src/Main.fai").write_bytes(b"changed")
        after = compiler.identity(root, {}, (HOST, "test"))
        self.assertEqual(compiler.source_id(root), host)
        self.assertNotEqual(before["sourceId"], after["sourceId"])
        self.assertNotEqual(before["key"], after["key"])
        self.assertEqual(compiler.native_key(before, root), compiler.native_key(after, root))


class NativeGraphTests(unittest.TestCase):
    def setUp(self):
        root = Path("workspace")
        self.members = {
            name: {"name": name, "id": name, "source": None,
                   "manifest_path": str(root / "crates" / name / "Cargo.toml"),
                   "targets": [{"name": name, "src_path": str(root / "crates" / name / "src/lib.rs")}],
                   "features": dict.fromkeys(self_hosted.NATIVE_FEATURES.get(name, set())),
                   "dependencies": []}
            for name in self_hosted.NATIVE_PACKAGES
        }
        self.graph = {"workspace_root": str(root), "workspace_members": sorted(self.members),
                      "workspace_default_members": sorted(self.members), "packages": list(self.members.values())}

    def test_native_runtime_and_adapter_are_permitted(self):
        self.graph["packages"].append({"name": "serde", "source": "registry"})
        self.assertEqual(self_hosted.check_graph(self.graph), ["fai-clif-adapter", "fai-runtime"])

    def test_native_test_targets_cannot_point_into_the_compiler(self):
        self.members["fai-runtime"]["targets"].append({
            "name": "host", "src_path": "workspace/crates/fai-runtime/../../compiler/host.rs"})
        with self.assertRaisesRegex(compiler.BundleError, "native target outside fai-runtime: host"):
            self_hosted.check_graph(self.graph)

    def test_only_the_runtime_and_adapter_have_tracked_rust_sources(self):
        files = subprocess.check_output(
            ["git", "ls-files", "-z", "--", "*.rs", "Cargo.toml", "*/Cargo.toml"], cwd=compiler.ROOT)
        paths = {path for path in files.decode().split("\0") if path}
        roots = ("crates/fai-runtime/", "crates/fai-clif-adapter/")
        self.assertEqual({name for name in paths if not name.startswith(roots)}, {"Cargo.toml"})
        # The runtime allocator's nightly libFuzzer target has its own manifest.
        manifests = {prefix + "Cargo.toml" for prefix in roots} | {"crates/fai-runtime/fuzz/Cargo.toml"}
        self.assertEqual({name for name in paths if name.endswith("/Cargo.toml")}, manifests)

    def test_a_workspace_member_cannot_be_hidden_from_default_builds(self):
        self.graph["workspace_default_members"].remove("fai-runtime")
        with self.assertRaisesRegex(compiler.BundleError, "selected by default"):
            self_hosted.check_graph(self.graph)

    def test_a_missing_native_crate_is_rejected_even_if_cargo_omits_it_everywhere(self):
        self.graph["workspace_members"].remove("fai-clif-adapter")
        self.graph["workspace_default_members"].remove("fai-clif-adapter")
        self.graph["packages"].remove(self.members["fai-clif-adapter"])
        with self.assertRaisesRegex(compiler.BundleError, "incomplete.*fai-clif-adapter"):
            self_hosted.check_graph(self.graph)

    def test_a_transitive_local_crate_must_be_a_reviewed_workspace_member(self):
        self.graph["packages"].append({"name": "other", "source": None})
        with self.assertRaisesRegex(compiler.BundleError, "unexpected native Cargo package: other"):
            self_hosted.check_graph(self.graph)

    def test_path_identity_is_checked_for_renamed_target_specific_dev_dependencies(self):
        self.members["fai-clif-adapter"]["dependencies"].append({
            "name": "fai-runtime", "rename": "test_support", "path": "outside",
            "kind": "dev", "target": "cfg(windows)",
        })
        with self.assertRaisesRegex(compiler.BundleError, "unexpected path dependency of fai-clif-adapter: fai-runtime"):
            self_hosted.check_graph(self.graph)

    def test_new_features_must_be_reviewed_even_when_disabled_by_default(self):
        self.members["fai-clif-adapter"]["features"]["different-backend"] = []
        with self.assertRaisesRegex(compiler.BundleError, "unexpected native feature.*different-backend"):
            self_hosted.check_graph(self.graph)

    def test_external_fai_package_cannot_shadow_native_code(self):
        self.graph["packages"].append({"name": "fai-driver", "source": "registry"})
        with self.assertRaisesRegex(compiler.BundleError, "external Fai dependency: fai-driver"):
            self_hosted.check_graph(self.graph)

    def test_a_second_copy_of_a_workspace_package_is_rejected(self):
        self.graph["packages"].append(self.members["fai-runtime"])
        with self.assertRaisesRegex(compiler.BundleError, "unexpected native Cargo package: fai-runtime"):
            self_hosted.check_graph(self.graph)


class NativeToolCacheTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.cache = self.root / "cache"
        (self.root / "scripts").mkdir()
        (self.root / "scripts/compiler-inputs.json").write_text(json.dumps({
            "schemaVersion": 1, "files": ["driver.rs", "runtime.rs", "adapter.rs", "Cargo.lock"], "trees": [],
        }))
        for name in ("driver.rs", "runtime.rs", "adapter.rs", "Cargo.lock"):
            (self.root / name).write_text(name)
        self.expected = {"target": HOST, "compatibility": "glibc", "profile": "ci", "environment": {}}
        self.paths = self_hosted.native_tools(self.root, {}, "ci", HOST, build=False)
        for name, path in self.paths.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(name.encode())
            path.chmod(0o755)
        self.graph = self.enterContext(patch.object(self_hosted, "native_graph"))
        self.build = self.enterContext(patch("subprocess.run"))
        self.archive = self.enterContext(patch("native_archive.build"))

    def prepare(self):
        return self_hosted.cached_tools(self.root, {}, self.expected, self.cache)

    def test_cold_cache_is_independent_of_cargo_outputs(self):
        tools = self.prepare()
        shutil.rmtree(self.root / "target")
        self.assertEqual(self.prepare(), tools)
        self.assertEqual({k: v.read_text() for k, v in tools.items()}, {k: k for k in self.paths})
        self.graph.assert_called_once()
        self.build.assert_called_once()
        self.archive.assert_called_once()

    def test_runtime_change_cannot_reuse_an_old_archive(self):
        old = self.prepare()
        (self.root / "runtime.rs").write_text("other")
        self.assertNotEqual(self.prepare(), old)
        self.assertEqual(self.build.call_count, 2)

    def test_adapter_change_invalidates_the_native_cache(self):
        before = compiler.native_key(self.expected, self.root)
        (self.root / "adapter.rs").write_text("other")
        self.assertNotEqual(before, compiler.native_key(self.expected, self.root))

    def test_a_new_client_or_standard_source_reuses_only_the_raw_native_inputs(self):
        spec = self.root / "scripts/compiler-inputs.json"
        data = json.loads(spec.read_bytes())
        data["files"].extend(["compiler/host/client/Client.fai", "std/core/Prelude.fai"])
        spec.write_text(json.dumps(data))
        for name in data["files"][-2:]:
            source = self.root / name
            source.parent.mkdir(parents=True)
            source.write_text("before")
        native = compiler.native_key(self.expected, self.root)
        for name in data["files"][-2:]:
            before = compiler.source_id(self.root)
            (self.root / name).write_text("changed")
            self.assertNotEqual(before, compiler.source_id(self.root))
            self.assertEqual(native, compiler.native_key(self.expected, self.root))

    def test_build_settings_separate_native_tools(self):
        def key(**options):
            return compiler.native_key({**self.expected, **options}, self.root)
        self.assertEqual(len({key(), key(environment={"RUSTFLAGS": "-C panic=abort"}),
                              key(profile="package-dev"), key(target="aarch64-apple-darwin"),
                              key(compatibility="other")}), 5)

    def test_replaced_adapter_is_rejected_before_use(self):
        self.prepare()["fai-clif-adapter"].write_bytes(b"wrong")
        with self.assertRaisesRegex(compiler.BundleError, "checksums"):
            self.prepare()

    def test_custom_cargo_output_directory_applies_to_all_native_tools(self):
        env = {"CARGO_TARGET_DIR": "other"}
        paths = self_hosted.native_tools(self.root, env, "ci", HOST, build=False)
        self.assertEqual({p.relative_to(self.root).as_posix() for p in paths.values()},
                          {"other/ci/fai-clif-adapter", "other/ci/runtime.zip"})

    def test_incomplete_native_cache_cannot_be_reused(self):
        self.prepare()["runtime"].unlink()
        with self.assertRaisesRegex(compiler.BundleError, "inventory"):
            self.prepare()

    def test_late_native_edit_leaves_no_published_tools(self):
        self.build.side_effect = lambda *a, **kw: (self.root / "driver.rs").write_text("changed")
        with self.assertRaisesRegex(compiler.BundleError, "native inputs changed"):
            self.prepare()
        self.assertFalse(list(self.cache.rglob("manifest.json")))

    def test_compiler_and_native_edits_leave_the_published_producer_independent(self):
        before = compiler.identity(compiler.ROOT, {}, (HOST, "glibc"), "ci")
        keys = compiler.cache_paths(self.cache, before)
        self.assertEqual(Path(keys["producerDir"]).name, self_hosted.pinned(compiler.ROOT, HOST)["buildInfo"]["toolBuildId"])
        self.assertEqual(Path(keys["nativeDir"]).name, compiler.native_key(before))
        self.assertEqual(len({keys["nativeKey"], keys["producerKey"], keys["key"]}), 3)


class KitFixture(unittest.TestCase):
    def make_kit(self, target=HOST, profile="ci"):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.kit = self.root / "original"
        suffix = ".exe" if "windows" in target else ""
        runtime, library = ("fai_runtime.lib", "external.lib") if suffix else ("libfai_runtime.a", "libexternal.a")
        self.identity = {"implementation": "fai", "key": "b" * 64, "target": target,
                         "sourceId": "a" * 64, "profile": profile}
        self.host = {"target": target, "sourceId": "c" * 64, "toolBuildId": "d" * 64,
                     "version": "0.3.0-alpha", "profile": profile, "debugAssertions": profile == "ci",
                     "nativeLibraries": [library]}
        self.sdk = {"schemaVersion": 1, "runtimeAbiVersion": 1, "compiler": self.host,
                    "archive": runtime, "allocationCounters": profile == "ci", "files": {}}
        for name in ("lib/" + library, "lib/" + runtime, "std/core/Prelude.fai", "runtime-abi.json"):
            self.sdk["files"][name] = self.write("sdk/" + name, name.encode())
        self.manifest = {"schemaVersion": 1, "target": target, "hostToolBuildId": self.host["toolBuildId"],
                         "sources": self.identity["sourceId"], "client": self.write("bin/fai" + suffix, b"client"),
                         "compiler": self.write("libexec/fai-compiler" + suffix, b"compiler"),
                         "adapter": self.write("libexec/fai-clif-adapter" + suffix, b"adapter")}
        self.seal()

    def write(self, path, data):
        item = self.kit / path
        item.parent.mkdir(exist_ok=True, parents=True)
        item.write_bytes(data)
        if path.startswith(("bin/", "libexec/")):
            item.chmod(0o755)
        return compiler.file_digest(item)

    def seal(self):
        self.manifest["sdk"] = self.write("sdk/manifest.json", json.dumps(self.sdk).encode())
        key = self.write("candidate.json", json.dumps(self.manifest).encode())
        self.info = {**self.host, "sourceId": self.identity["sourceId"], "toolBuildId": key, "backendBuildId": key,
                     "selfHosted": {name + "Sha256": self.manifest[name] for name in ("compiler", "adapter", "sdk")}}


class ProducerKitTests(KitFixture):
    def prepare(self, target=HOST):
        self.make_kit(target, "release")
        self.write("metadata.json", json.dumps(self.info).encode())
        self.write("LICENSE", b"license")
        self.cache = self.root / "compiler cache"
        self.target = target
        self.client = Path("bin") / compiler.executable_name(self.info)
        extension = "zip" if "windows" in target else "tar.gz"
        self.archive = self.root / f"fai-0.3.0-alpha-{target}.{extension}"
        self.payload = {p.relative_to(self.kit).as_posix(): p.read_bytes()
                        for p in self.kit.rglob("*") if p.is_file()}
        self.enterContext(patch.dict(os.environ, {}, clear=True))
        self.download = self.enterContext(patch("urllib.request.urlopen"))
        self.invoke = self.enterContext(patch("subprocess.check_output", return_value=json.dumps(self.info)))

    def pin_archive(self):
        release.make_archive(self.archive, self.payload)
        self.pin_bytes()

    def pin_bytes(self):
        asset = {"name": self.archive.name, "size": self.archive.stat().st_size,
                 "sha256": compiler.file_digest(self.archive), "executableSha256": self.manifest["client"]}
        entry = {"compiler": asset, "buildInfo": self.info}
        self.enterContext(patch.object(self_hosted, "pinned", return_value=entry))
        self.download.return_value = io.BytesIO(self.archive.read_bytes())

    def fetch(self, online=True):
        return self_hosted.producer(compiler.ROOT, self.target, self.cache, fetch=online)

    def test_cold_fetch_and_offline_hit_use_the_complete_release(self):
        self.prepare()
        self.pin_archive()
        binary = self.fetch()
        self.assertEqual(binary, self.fetch(online=False))
        self.download.assert_called_once_with(
            "https://github.com/Krzysztof-Cieslak/fai/releases/download/v0.3.0-alpha/" + self.archive.name,
            timeout=180)
        self.assertEqual(binary.parent.parent.name, self.info["toolBuildId"])
        self.assertEqual(binary, binary.parent.parent / self.client)
        self_hosted.verify_identity(binary.parent.parent, self.info)

    def test_windows_zip_preserves_the_worker_adapter_and_native_libraries(self):
        self.prepare("aarch64-pc-windows-msvc")
        self.pin_archive()
        binary = self.fetch()
        self.assertEqual(binary.name, "fai.exe")
        self_hosted.verify_identity(binary.parent.parent, self.info)

    def test_installer_receipt_does_not_prevent_using_an_existing_release(self):
        self.prepare()
        self.pin_archive()
        self.write("receipt.json", b"{}")
        os.environ["FAI_BOOTSTRAP_COMPILER"] = str(self.kit / self.client)
        self.assertEqual(self.fetch(), self.kit / self.client)
        self.download.assert_not_called()

    def test_altered_worker_in_an_explicit_kit_is_rejected_before_execution(self):
        self.prepare()
        self.pin_archive()
        self.write("libexec/fai-compiler", b"changed")
        os.environ["FAI_BOOTSTRAP_COMPILER"] = str(self.kit / self.client)
        with self.assertRaisesRegex(compiler.BundleError, "checksum mismatch"):
            self.fetch()
        self.invoke.assert_not_called()
        self.download.assert_not_called()

    def test_unlisted_sdk_input_on_cache_hit_is_rejected_before_execution(self):
        self.prepare()
        self.pin_archive()
        kit = self.fetch().parent.parent
        self.invoke.reset_mock()
        (kit / "sdk/std/core/Extra.fai").write_bytes(b"module Extra")
        with self.assertRaisesRegex(compiler.BundleError, "unexpected"):
            self.fetch(online=False)
        self.invoke.assert_not_called()

    def test_rewritten_sdk_and_matching_local_checksums_cannot_change_the_pin(self):
        self.prepare()
        self.pin_archive()
        self.sdk["files"]["lib/libfai_runtime.a"] = self.write("sdk/lib/libfai_runtime.a", b"other runtime")
        self.seal()
        os.environ["FAI_BOOTSTRAP_COMPILER"] = str(self.kit / self.client)
        with self.assertRaisesRegex(compiler.BundleError, "checksum mismatch: candidate.json"):
            self.fetch()
        self.invoke.assert_not_called()

    def test_an_incomplete_download_is_never_extracted_or_cached(self):
        self.prepare()
        self.pin_archive()
        self.download.return_value = io.BytesIO(self.archive.read_bytes()[:-1])
        with self.assertRaisesRegex(compiler.BundleError, "archive checksum"):
            self.fetch()
        self.invoke.assert_not_called()
        self.assertFalse(list(self.cache.rglob("candidate.json")))

    def test_archive_metadata_must_describe_the_selected_kit(self):
        self.prepare()
        self.payload["metadata.json"] = b"{}"
        self.pin_archive()
        with self.assertRaisesRegex(compiler.BundleError, "archive metadata"):
            self.fetch()
        self.invoke.assert_not_called()

    def test_wrong_build_info_is_never_published_to_cache(self):
        self.prepare()
        self.pin_archive()
        self.invoke.return_value = json.dumps({**self.info, "toolBuildId": "b" * 64})
        with self.assertRaisesRegex(compiler.BundleError, "identity mismatch"):
            self.fetch()
        self.assertFalse(list(self.cache.rglob("candidate.json")))

    def test_missing_adapter_is_rejected_before_use(self):
        self.prepare()
        del self.payload["libexec/fai-clif-adapter"]
        self.pin_archive()
        with self.assertRaisesRegex(compiler.BundleError, "fai-clif-adapter"):
            self.fetch()
        self.invoke.assert_not_called()
        self.assertFalse(list(self.cache.rglob("candidate.json")))

    def test_windows_archive_cannot_write_outside_the_kit(self):
        self.prepare("x86_64-pc-windows-msvc")
        self.payload["../wrong"] = b"unrelated"
        self.pin_archive()
        with self.assertRaisesRegex(compiler.BundleError, "unsafe"):
            self.fetch()
        self.invoke.assert_not_called()

    def test_tar_link_is_not_an_archive_file(self):
        self.prepare()
        link = tarfile.TarInfo("sdk/std/Other.fai")
        link.type = tarfile.SYMTYPE
        link.linkname = "core/Prelude.fai"
        with tarfile.open(self.archive, "w:gz") as tar:
            tar.addfile(link)
        self.pin_bytes()
        with self.assertRaisesRegex(compiler.BundleError, "unsafe"):
            self.fetch()
        self.invoke.assert_not_called()

    def test_duplicate_tar_member_is_rejected(self):
        self.prepare()
        with tarfile.open(self.archive, "w:gz") as tar:
            tar.addfile(tarfile.TarInfo("bin/fai"))
            tar.addfile(tarfile.TarInfo("bin/fai"))
        self.pin_bytes()
        with self.assertRaisesRegex(compiler.BundleError, "duplicate"):
            self.fetch()
        self.invoke.assert_not_called()

    def test_isolated_build_rechecks_the_kit_after_native_tool_preparation(self):
        self.prepare()
        self.pin_archive()
        binary = self.fetch()
        (binary.parent.parent / "sdk/std/core/Prelude.fai").write_bytes(b"changed")
        with patch.object(qualify_compiler, "OUT", self.root), \
                patch.object(self_hosted, "export_sdk", return_value=(self.root, {})), \
                patch.object(qualify_compiler.rebuild, "create") as build:
            with self.assertRaisesRegex(compiler.BundleError, "checksum mismatch: sdk/std/core/Prelude.fai"):
                qualify_compiler.isolated_build(HOST, "revision", binary, [], {})
        build.assert_not_called()


class KitTests(KitFixture):
    def setUp(self):
        self.make_kit()

    def seal(self):
        super().seal()
        contents = {name: compiler.file_digest(p) for name, p in self_hosted.files(self.kit, HOST).items()}
        semantics = dict.fromkeys(("signatures", "locals", "reachable", "typed", "owned", "representations"), "d" * 64)
        self.proof = {"producer": self_hosted.pinned(compiler.ROOT, HOST)["buildInfo"]["toolBuildId"],
                      "first": "e" * 64, "second": self.manifest["compiler"], "objectDigest": "f" * 64,
                      "snapshot": "a" * 64, "semantics": {**semantics, "definitions": 2, "blocks": 4}, "objects": 3}
        self.write("manifest.json", json.dumps({"identity": self.identity, "files": contents,
                                                "buildInfo": self.info, "selfBuild": self.proof}).encode())

    def report(self, **changes):
        return {"target": HOST, "buildInfo": self.info,
                "selfBuild": {**self.proof, "third": self.manifest["compiler"], **changes}}

    def test_release_rebuild_matches_the_actual_packaged_compiler(self):
        release.verify_self_build(self.report())

    def test_unreproduced_development_kit_cannot_be_released(self):
        with self.assertRaisesRegex(release.ReleaseError, "self-build"):
            release.verify_self_build({"target": HOST, "buildInfo": self.info, "selfBuild": self.proof})

    def test_generations_must_agree_even_if_the_secondary_report_is_valid(self):
        with self.assertRaisesRegex(release.ReleaseError, "self-build"):
            release.verify_self_build(self.report(third="b" * 64))

    def test_native_only_observations_without_typed_ir_cannot_be_released(self):
        del self.proof["semantics"]["typed"]
        with self.assertRaisesRegex(release.ReleaseError, "self-build"):
            release.verify_self_build(self.report())

    def test_mismatched_object_inventory_fails(self):
        with self.assertRaisesRegex(release.ReleaseError, "self-build"):
            release.verify_self_build(self.report(objects=4))

    def test_two_matching_builds_from_an_untrusted_producer_are_rejected(self):
        with self.assertRaisesRegex(release.ReleaseError, "self-build"):
            release.verify_self_build(self.report(producer="b" * 64))

    def test_the_client_alone_cannot_identify_a_self_hosted_producer(self):
        client = self_hosted.pinned(compiler.ROOT, HOST)["compiler"]["executableSha256"]
        with self.assertRaisesRegex(release.ReleaseError, "self-build"):
            release.verify_self_build(self.report(producer=client))

    def test_cold_restore_preserves_every_file_and_worker_mode_without_invoking_cargo(self):
        archive = self.root / "bundle.zip"
        with patch("subprocess.run") as run, patch("subprocess.check_output") as command:
            compiler.pack(self.kit / "bin/fai", archive)
            client = compiler.restore(archive, self.root / "cache", self.identity)
            directory = client.parent.parent
            self.assertEqual(client, directory / "bin/fai")
            self.assertEqual(compiler.validate(directory, self.identity), client)
            self.assertEqual((directory / "libexec/fai-compiler").read_bytes(), b"compiler")
            self.assertEqual((directory / "sdk/lib/libexternal.a").read_bytes(), b"lib/libexternal.a")
            if os.name != "nt":
                self.assertEqual((directory / "libexec/fai-clif-adapter").stat().st_mode & 0o777, 0o755)
        run.assert_not_called()
        command.assert_not_called()

    def test_a_complete_cache_hit_needs_no_build_or_download(self):
        cached = self.root / self.identity["key"]
        self.kit.rename(cached)
        with (patch.object(compiler, "identity", return_value=self.identity),
              patch("subprocess.run", side_effect=AssertionError("unexpected build")),
              patch("subprocess.check_output", side_effect=AssertionError("unexpected lookup"))):
            self.assertEqual(compiler.ensure(cache=self.root, profile="ci"), cached / "bin/fai")

    def test_a_ci_bundle_cannot_be_relabelled_for_package_development(self):
        self.identity["profile"] = "package-dev"
        self.seal()
        with self.assertRaisesRegex(compiler.BundleError, "provenance"):
            compiler.validate(self.kit, self.identity)

    def test_a_bundle_without_assertions_is_rejected(self):
        self.host["debugAssertions"] = False
        self.seal()
        with self.assertRaisesRegex(compiler.BundleError, "provenance"):
            compiler.validate(self.kit, self.identity)

    def test_cache_archive_cannot_cross_profile_boundaries(self):
        archive = self.root / "compiler.zip"
        compiler.pack(self.kit / "bin/fai", archive)
        with self.assertRaisesRegex(compiler.BundleError, "identity"):
            compiler.restore(archive, self.root / "cache", {**self.identity, "profile": "package-dev"})

    def test_an_old_cache_archive_cannot_supply_a_standalone_client(self):
        archive = self.root / "compiler.zip"
        with zipfile.ZipFile(archive, "w") as zipped:
            zipped.writestr("manifest.json", "{}")
            zipped.writestr("fai", "standalone")
        with self.assertRaisesRegex(compiler.BundleError, "unsafe"):
            compiler.restore(archive, self.root / "cache", self.identity)
        self.assertFalse((self.root / "cache" / self.identity["key"]).exists())

    def test_missing_compiler_is_rejected_even_with_a_valid_client(self):
        (self.kit / "libexec/fai-compiler").unlink()
        with self.assertRaises(compiler.BundleError):
            compiler.validate(self.kit, self.identity)

    def test_changed_adapter_is_never_accepted_as_a_cache_hit(self):
        self.write("libexec/fai-clif-adapter", b"changed")
        with self.assertRaisesRegex(compiler.BundleError, "checksum mismatch"):
            compiler.validate(self.kit, self.identity)

    def test_unlisted_module_is_rejected(self):
        self.write("sdk/std/core/Another.fai", b"module Another")
        with self.assertRaisesRegex(compiler.BundleError, "unexpected files"):
            compiler.validate(self.kit, self.identity)

    def test_sdk_from_another_host_is_rejected_even_with_updated_checksums(self):
        self.manifest["hostToolBuildId"] = "e" * 64
        self.seal()
        with self.assertRaisesRegex(compiler.BundleError, "incompatible"):
            compiler.validate(self.kit, self.identity)

    def test_manifest_cannot_omit_a_required_link_input(self):
        (self.kit / "sdk/lib/libexternal.a").unlink()
        del self.sdk["files"]["lib/libexternal.a"]
        self.seal()
        with self.assertRaisesRegex(compiler.BundleError, "incomplete"):
            compiler.validate(self.kit, self.identity)

    def test_sdk_cannot_overwrite_its_manifest_digest(self):
        self.sdk["files"]["manifest.json"] = "0" * 64
        self.seal()
        with self.assertRaisesRegex(compiler.BundleError, "own checksum"):
            compiler.validate(self.kit, self.identity)

    def test_counter_free_sdk_cannot_supply_an_instrumented_toolchain(self):
        self.sdk["allocationCounters"] = False
        self.seal()
        with self.assertRaisesRegex(compiler.BundleError, "incompatible"):
            compiler.validate(self.kit, self.identity)

    def test_windows_devices_are_not_library_filenames(self):
        self.assertFalse(self_hosted.file_allowed("sdk/lib/AuX.lib", True))

    def test_windows_devices_cannot_be_module_directories(self):
        self.assertFalse(self_hosted.file_allowed("sdk/std/COM1/Module.fai", True))

    def test_restore_fails_before_publishing_a_kit_with_an_unsafe_member(self):
        archive = self.root / "bundle.zip"
        compiler.pack(self.kit / "bin/fai", archive)
        with zipfile.ZipFile(archive, "a") as zipped:
            zipped.writestr("sdk/std/../../Outside.fai", b"module Outside")
        with self.assertRaisesRegex(compiler.BundleError, "unsafe"):
            compiler.restore(archive, self.root / "cache", self.identity)
        self.assertFalse((self.root / "cache" / self.identity["key"]).exists())

    def test_symlink_archive_members_are_rejected(self):
        archive = self.root / "bundle.zip"
        compiler.pack(self.kit / "bin/fai", archive)
        with zipfile.ZipFile(archive, "a") as zipped:
            member = zipfile.ZipInfo("sdk/std/core/Alias.fai")
            member.external_attr = (stat.S_IFLNK | 0o777) << 16
            zipped.writestr(member, "Prelude.fai")
        with self.assertRaisesRegex(compiler.BundleError, "unsafe"):
            compiler.restore(archive, self.root / "cache", self.identity)


class StandardCases(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "Library.fai").write_bytes("// λ\nexample: true\nforall a: a = a\n".encode())
        self.sites = compiler_tests.standard_sites(root)
        self.report = {"schemaVersion": 1, "ok": True, "compilation": {"ok": True, "diagnostics": []},
                       "focused": False, "filtered": 0, "seed": 42, "trials": 128, "maxSize": 100,
                       "results": [{"path": "\0standard:Library", "kind": kind, "span": [at, at + 1],
                                    "status": "passed", "code": "", "failures": [], "termination": None}
                                   for kind, at in (("example", 6), ("forall", 20))]}

    def test_standard_sites_use_byte_offsets_after_multibyte_text(self):
        self.assertEqual(compiler_tests.check_standard(self.report, self.sites), {"example": 1, "forall": 1})

    def test_resolver_work_directory_does_not_supply_sample_contracts(self):
        project = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (project / ".fai").mkdir()
        (project / ".fai/Old.fai").write_bytes(b"example: false\n")
        source = project / "Main.fai"
        source.write_bytes(b"example: true\n")
        self.assertEqual(list(verify.source_contracts(project)), [(source, 0, "example")])

    def test_duplicate_success_does_not_cover_a_lost_property(self):
        self.report["results"][1] = self.report["results"][0]
        with self.assertRaisesRegex(ValueError, "repeated"):
            compiler_tests.check_standard(self.report, self.sites)

    def test_a_missing_standard_contract_is_a_failure(self):
        self.report["results"].pop()
        with self.assertRaisesRegex(ValueError, "missing"):
            compiler_tests.check_standard(self.report, self.sites)

    def test_a_disk_path_cannot_substitute_for_a_trusted_module(self):
        self.report["results"][0]["path"] = "<std>/Library.fai"
        with self.assertRaisesRegex(ValueError, "invalid"):
            compiler_tests.check_standard(self.report, self.sites)


class ReleaseAssemblyTests(unittest.TestCase):
    """Native binaries differ by host. All hosts must agree on the Fai program."""

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.source = self.root / "inputs"
        self.source.mkdir()
        self.version = "0.3.0-alpha"
        self.commit = "c" * 40
        self.enterContext(patch.object(release, "git", return_value=self.commit))
        self.enterContext(patch.object(self_hosted, "sources", return_value="a" * 64))
        for path in ("scripts/release-targets.json", "bootstrap/producer.json"):
            (self.root / path).parent.mkdir()
            shutil.copyfile(compiler.ROOT / path, self.root / path)
        shutil.copytree(compiler.ROOT / "scripts/install", self.root / "scripts/install")
        for host in release.config(self.root)["targets"]:
            target = host["target"]
            digest = hashlib.sha256(target.encode()).hexdigest()
            pin = self_hosted.pinned(self.root, target)
            observations = dict.fromkeys(("signatures", "locals", "reachable", "typed", "owned", "representations"),
                                         "b" * 64)
            report = {
                "version": self.version, "commit": self.commit, "target": target, "dirty": False,
                "minimumSystem": host["minimumSystem"],
                "buildInfo": {"version": self.version, "profile": "release", "target": target,
                              "debugAssertions": False, "sourceId": "a" * 64,
                              "toolBuildId": digest, "backendBuildId": digest,
                              "selfHosted": {"compilerSha256": digest, "adapterSha256": digest, "sdkSha256": digest}},
                "selfBuild": {"producer": pin["buildInfo"]["toolBuildId"], "first": "d" * 64,
                              "second": digest, "third": digest, "snapshot": digest, "objects": 5,
                              "objectDigest": digest, "semantics": {**observations, "definitions": 4, "blocks": 16}},
            }
            for kind, prefix in (("compiler", "fai"), ("installer", "fai-installer")):
                extension = "zip" if "windows" in target else "tar.gz"
                path = self.source / f"{prefix}-{self.version}-{target}.{extension}"
                path.write_bytes((kind + target).encode())
                report[kind] = {"name": path.name, "size": path.stat().st_size, "sha256": release.sha(path),
                                "executableSha256": digest}
            (self.source / f"target-{target}.json").write_text(json.dumps(report))

    def assemble(self):
        return release.assemble(self.version, self.source, self.root / "out", self.root)

    def test_allow_native_objects_to_differ_across_all_six_hosts(self):
        manifest = self.assemble()
        self.assertEqual(manifest["tag"], "v0.3.0-alpha")
        self.assertEqual(len({item["buildInfo"]["selfHosted"]["compilerSha256"]
                              for item in manifest["targets"].values()}), 6)
        self.assertEqual(manifest["minimumInstaller"], "0.3.0-alpha")

    def test_ownership_disagreement_blocks_assembly_despite_exact_native_rebuilds(self):
        path = self.source / f"target-{HOST}.json"
        report = json.loads(path.read_bytes())
        report["selfBuild"]["semantics"]["owned"] = "e" * 64
        path.write_text(json.dumps(report))
        with self.assertRaisesRegex(release.ReleaseError, "disagree"):
            self.assemble()
        self.assertFalse((self.root / "out/release.json").exists())

    def test_a_consistently_stale_source_digest_still_fails(self):
        with patch.object(self_hosted, "sources", return_value="f" * 64), \
                self.assertRaisesRegex(release.ReleaseError, "selected compiler sources"):
            self.assemble()

    def test_incomplete_matrix_cannot_be_published(self):
        (self.source / "target-x86_64-apple-darwin.json").unlink()
        with self.assertRaisesRegex(release.ReleaseError, "incomplete release matrix"):
            self.assemble()

    def native_reports(self):
        """Use the same self-build observations for local assertion-enabled comparisons."""
        self.enterContext(patch.object(qualify_compiler.rebuild, "history", return_value=self.commit))
        self.enterContext(patch.dict(os.environ, BOOTSTRAP_REVISION=self.commit))
        self.enterContext(redirect_stdout(io.StringIO()))
        directory = self.root / "reports"
        directory.mkdir()
        for target in qualify_compiler.portable.targets():
            row = json.loads((self.source / f"target-{target}.json").read_bytes())
            row["buildInfo"].update(profile="ci", debugAssertions=True)
            row.update(schemaVersion=1, fixtures=sorted(verify.CASES),
                       nativePackages=sorted(self_hosted.NATIVE_PACKAGES))
            (directory / f"native-{target}.json").write_text(json.dumps(row))
        return directory

    def test_native_reports_accept_host_specific_objects(self):
        qualify_compiler.reports(self.native_reports())

    def test_native_reports_reject_an_absent_host(self):
        directory = self.native_reports()
        (directory / f"native-{HOST}.json").unlink()
        with self.assertRaisesRegex(ValueError, "missing or unexpected"):
            qualify_compiler.reports(directory)

    def test_native_reports_reject_unreviewed_dependencies(self):
        directory = self.native_reports()
        path = directory / f"native-{HOST}.json"
        row = json.loads(path.read_bytes())
        row["nativePackages"].append("unexpected")
        path.write_text(json.dumps(row))
        with self.assertRaisesRegex(ValueError, "incorrect source, host or test coverage"):
            qualify_compiler.reports(directory)

    def test_native_reports_reject_a_missing_program(self):
        directory = self.native_reports()
        path = directory / f"native-{HOST}.json"
        row = json.loads(path.read_bytes())
        row["fixtures"].pop()
        path.write_text(json.dumps(row))
        with self.assertRaisesRegex(ValueError, "incorrect source, host or test coverage"):
            qualify_compiler.reports(directory)

    def test_native_reports_reject_different_ownership(self):
        directory = self.native_reports()
        path = directory / f"native-{HOST}.json"
        row = json.loads(path.read_bytes())
        row["selfBuild"]["semantics"]["owned"] = "e" * 64
        path.write_text(json.dumps(row))
        with self.assertRaisesRegex(ValueError, "semantics differ"):
            qualify_compiler.reports(directory)


class SdkTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for path in ("runtime-abi.json", "std/core/Prelude.fai", "lib/libfai_runtime.a"):
            file = self.root / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text("fixture")
        self.metadata = {
            "compiler": {"target": "linux", "profile": "ci", "nativeLibraries": []},
            "schemaVersion": 1, "runtimeAbiVersion": 1, "allocationCounters": True,
            "files": self_hosted.sdk_contents(self.root),
        }
        self.identity = self.save()

    def save(self):
        path = self.root / "manifest.json"
        self_hosted.write_json(path, self.metadata)
        return compiler.file_digest(path)

    def test_valid_sdk(self):
        self.assertEqual(self_hosted.validate_sdk(self.root, self.identity, "linux", "ci"),
                         self.metadata)

    def test_foreign_target(self):
        with self.assertRaisesRegex(compiler.BundleError, "incompatible"):
            self_hosted.validate_sdk(self.root, self.identity, "other", "ci")

    def test_wrong_abi(self):
        self.metadata["runtimeAbiVersion"] = 2
        with self.assertRaisesRegex(compiler.BundleError, "incompatible"):
            self_hosted.validate_sdk(self.root, self.save(), "linux", "ci")

    def test_missing_archive(self):
        (self.root / "lib/libfai_runtime.a").unlink()
        with self.assertRaisesRegex(compiler.BundleError, "checksums"):
            self_hosted.validate_sdk(self.root, self.identity, "linux", "ci")

    def test_unsigned_library_source(self):
        (self.root / "std/Fake.fai").write_text("module Fake")
        with self.assertRaisesRegex(compiler.BundleError, "checksums"):
            self_hosted.validate_sdk(self.root, self.identity, "linux", "ci")

    def test_rewritten_manifest(self):
        self.metadata["nativeFlags"] = ["-lm"]
        self.save()
        with self.assertRaisesRegex(compiler.BundleError, "identity"):
            self_hosted.validate_sdk(self.root, self.identity, "linux", "ci")

    @unittest.skipIf(os.name == "nt", "Windows symlinks need developer privileges")
    def test_symlink_with_identical_content(self):
        path = self.root / "std/core/Prelude.fai"
        path.unlink()
        path.symlink_to(self.root / "runtime-abi.json")
        with self.assertRaisesRegex(compiler.BundleError, "symlink"):
            self_hosted.validate_sdk(self.root, self.identity, "linux", "ci")


class RuntimeLayoutTests(unittest.TestCase):
    def setUp(self):
        self.layout = {
            "wordBytes": 8, "unit": 1, "float": 24, "int": 24,
            "compact": {"fields": 8, "bit": 1 << 63, "countShift": 59,
                        "scalarShift": 51, "tagShift": 40},
            "header": {"rc": 0, "descriptor": 8, "size": 16, "immortal": 1 << 38,
                       "shared": 1 << 39, "stateMask": (1 << 40) - 1},
            "string": {"length": 24, "bytes": 32},
            "array": {"length": 24, "elements": 32},
            "closure": {"arity": 32, "captures": 40, "code": 24, "env": 48},
        }

    def test_private_runtime_layout(self):
        self_hosted.validate_layout(self.layout)

    def test_count_mask_cannot_include_a_tag_bit(self):
        self.layout["header"]["stateMask"] |= 1 << 40
        with self.assertRaisesRegex(compiler.BundleError, "object or closure layout"):
            self_hosted.validate_layout(self.layout)

    def test_check_publication_bit_before_count_updates(self):
        self.layout["header"]["shared"] = 1 << 37
        with self.assertRaisesRegex(compiler.BundleError, "object or closure layout"):
            self_hosted.validate_layout(self.layout)

    def test_wrong_array_payload_offset(self):
        self.layout["array"]["elements"] = 24
        with self.assertRaisesRegex(compiler.BundleError, "array or scalar"):
            self_hosted.validate_layout(self.layout)

    def test_wrong_scalar_mask(self):
        self.layout["compact"]["scalarShift"] = 52
        with self.assertRaisesRegex(compiler.BundleError, "array or scalar"):
            self_hosted.validate_layout(self.layout)

    def test_wrong_closure_offset(self):
        self.layout["closure"]["env"] = 56
        with self.assertRaisesRegex(compiler.BundleError, "closure layout"):
            self_hosted.validate_layout(self.layout)
