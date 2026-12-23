"""The compiler producer, native dependencies and every installed component are checked."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import compiler
import compiler_tests
import qualify_compiler
import release
import self_hosted

HOST = "x86_64-unknown-linux-gnu"
NATIVE = "fai-cli v1.0.0|\nfai-driver v1.0.0|\nfai-clif-adapter v1.0.0|\nfai-runtime v1.0.0|native-libraries\n"


class ProducerTests(unittest.TestCase):
    def test_immutable_release_covers_every_native_build_target(self):
        targets = {row["target"] for row in release.config()["targets"]}
        pin = compiler.ROOT / "bootstrap/producer.json"
        self.assertEqual(compiler.file_digest(pin), self_hosted.PRODUCER)
        release_info = json.loads(pin.read_bytes())
        self.assertEqual(release_info["commit"], "0917a19969d170b8a7b9fdc8ed890148e24b3d56")
        self.assertEqual(release_info["targets"].keys(), targets)
        self.assertEqual(self_hosted.pinned(compiler.ROOT, HOST)["buildInfo"]["version"], "0.2.0")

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
        asset = self_hosted.pinned(compiler.ROOT, HOST)["compiler"]
        with self.assertRaisesRegex(compiler.BundleError, "archive checksum"):
            self_hosted.producer_binary(archive, root / "fai", asset)
        self.assertFalse((root / "fai").exists())

    def test_verified_windows_archive_only_yields_the_named_program(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        archive, binary = root / "compiler.zip", root / "fai.exe"
        with zipfile.ZipFile(archive, "w") as zipped:
            zipped.writestr("bin/fai.exe", b"program")
            zipped.writestr("../wrong", b"unrelated")
        asset = {"name": archive.name, "size": archive.stat().st_size, "sha256": compiler.file_digest(archive),
                 "executableSha256": hashlib.sha256(b"program").hexdigest()}
        self_hosted.producer_binary(archive, binary, asset)
        self.assertEqual(binary.read_bytes(), b"program")
        self.assertEqual(set(root.iterdir()), {archive, binary})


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

    def test_native_runtime_and_adapter_are_permitted(self):
        self.assertEqual(self_hosted.check_graph(NATIVE), ["fai-cli", "fai-clif-adapter", "fai-driver", "fai-runtime"])

    def test_transitive_rust_phase_is_rejected(self):
        with self.assertRaisesRegex(compiler.BundleError, "fai-types"):
            self_hosted.check_graph(NATIVE + "fai-types v0.2.0 (dependency)|\n")

    def test_enabling_reference_feature_is_rejected(self):
        with self.assertRaisesRegex(compiler.BundleError, "rust-reference"):
            self_hosted.check_graph(NATIVE + "fai-driver v0.2.0 (path)|default,rust-reference\n")

    def test_empty_graph_does_not_look_like_a_native_build(self):
        with self.assertRaisesRegex(compiler.BundleError, "incomplete"):
            self_hosted.check_graph("")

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


class KitTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.kit = self.root / "original"
        self.identity = {"implementation": "fai", "key": "b" * 64, "target": HOST,
                         "sourceId": "a" * 64, "profile": "ci"}
        self.host = {"target": HOST, "sourceId": "c" * 64, "toolBuildId": "d" * 64,
                     "version": "0.3.0-alpha", "profile": "ci", "debugAssertions": True,
                     "nativeLibraries": ["libexternal.a"]}
        self.sdk = {"schemaVersion": 1, "runtimeAbiVersion": 1, "compiler": self.host,
                    "archive": "libfai_runtime.a", "allocationCounters": True, "files": {}}
        for name in ("lib/libexternal.a", "lib/libfai_runtime.a", "std/core/Prelude.fai", "runtime-abi.json"):
            self.sdk["files"][name] = self.write("sdk/" + name, name.encode())
        self.manifest = {"schemaVersion": 1, "target": HOST, "hostToolBuildId": self.host["toolBuildId"],
                         "sources": self.identity["sourceId"], "client": self.write("bin/fai", b"client"),
                         "compiler": self.write("libexec/fai-compiler", b"compiler"),
                         "adapter": self.write("libexec/fai-clif-adapter", b"adapter")}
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
        contents = {name: compiler.file_digest(p) for name, p in self_hosted.files(self.kit, HOST).items()}
        semantics = dict.fromkeys(("signatures", "locals", "reachable", "typed", "owned", "representations"), "d" * 64)
        self.proof = {"producer": self_hosted.pinned(compiler.ROOT, HOST)["compiler"]["executableSha256"],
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
        self.assertEqual(list(compiler_tests.source_contracts(project)), [(source, 0, "example")])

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
                "selfBuild": {"producer": pin["compiler"]["executableSha256"], "first": "d" * 64,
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
