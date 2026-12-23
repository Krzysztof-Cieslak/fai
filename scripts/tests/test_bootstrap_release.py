"""The released compiler must be the exact published executable for this host."""

import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_release as release
import bootstrap_rebuild as rebuild
import compiler


class ReleaseChanges(unittest.TestCase):
    def setUp(self):
        self.history = {"old": ["crates/fai-types/src/infer/mod.rs"],
                        "new": ["crates/fai-clif-adapter/src/emit.rs", "compiler/src/Main.fai"]}
        self.enterContext(patch.object(release, "HISTORY", rebuild.digest(self.history)))
        self.enterContext(patch.object(release, "CHANGES", {"old": "inference"}))

    def test_every_revision_including_the_experimental_compiler_is_recorded(self):
        report = release.changes(self.history)
        self.assertEqual((report["commits"], report["paths"], report["changes"]), (2, 3, {"old": "inference"}))

    def test_missing_transient_path(self):
        self.history["new"].pop()
        with self.assertRaisesRegex(ValueError, "history"):
            release.changes(self.history)

    def test_review_cannot_omit_an_existing_rust_change(self):
        with patch.object(release, "CHANGES", {}), self.assertRaisesRegex(ValueError, "unreviewed Rust"):
            release.changes(self.history)


class RecursiveChecks(unittest.TestCase):
    def setUp(self):
        self.dir = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(release, "RECURSION", {"list": release.RECURSION["list"]}))
        self.errors = {"reference": [], "candidate": [
            {"code": "FAI3002", "severity": "error",
             "primary": {"file": "M.fai", "byteStart": 27, "byteEnd": 34}}]}
        self.symbols = {"symbols": [{"name": "bad", "signature": "'a -> 'b"}], "truncated": False}

    def invoke(self, tool, project, args, status=0):
        if args == ["query", "symbols"]:
            return self.symbols
        return {"ok": not self.errors[tool], "diagnostics": self.errors[tool]}

    def run_checks(self):
        clients = SimpleNamespace(tools=("reference", "candidate"), output=self.dir, invoke=self.invoke)
        release.recursive_checks(clients, self.dir)

    def test_known_acceptance_difference_is_recorded(self):
        self.run_checks()
        result = json.loads((self.dir / "recursive-equations.json").read_bytes())["list"]
        self.assertTrue(result["release"]["check"]["ok"])
        self.assertFalse(result["candidate"]["check"]["ok"])

    def test_a_shared_false_acceptance_cannot_pass(self):
        self.errors["candidate"].clear()
        with self.assertRaisesRegex(ValueError, "equation count"):
            self.run_checks()

    def test_scalar_offset_in_place_of_a_byte_offset(self):
        self.errors["candidate"][0]["primary"]["byteStart"] -= 1
        with self.assertRaisesRegex(ValueError, "wrong recursive diagnostic"):
            self.run_checks()

    def test_missing_both_editor_replies_is_detected(self):
        self.symbols["symbols"] = []
        with self.assertRaisesRegex(ValueError, "missing editor declarations"):
            self.run_checks()


class ReleasedCompiler(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        directory = Path(temp.name)
        self.host = "x86_64-unknown-linux-gnu"
        self.binary = directory / "fai"
        self.binary.write_bytes(b"published compiler")
        self.info = {"target": self.host, "version": "0.2.0", "profile": "release", "sourceId": "a" * 64}
        self.entry = {"buildInfo": self.info, "compiler": {"executableSha256": compiler.file_digest(self.binary)}}
        self.path = directory / "release.json"
        self.payload = {"schemaVersion": 1, "kind": "fai-compiler", "tag": "v0.2.0", "commit": release.COMMIT,
                        "targets": {self.host: self.entry}}
        rebuild.write(self.path, self.payload)
        self.enterContext(patch.object(release, "MANIFEST", compiler.file_digest(self.path)))
        self.command = self.enterContext(patch.object(release.portable, "command"))
        self.command.return_value = SimpleNamespace(stdout=json.dumps(self.info))

    def verify(self):
        return release.released(self.path, self.binary, self.host)

    def test_metadata_and_executable_agree(self):
        self.assertEqual(self.verify(), self.entry)
        self.command.assert_called_once_with([self.binary, "build-info"])

    def test_changed_binary_is_not_executed(self):
        self.binary.write_bytes(b"local copy")
        with self.assertRaisesRegex(ValueError, "different release executable"):
            self.verify()
        self.command.assert_not_called()

    def test_local_manifest_and_binary_cannot_replace_the_pinned_release(self):
        self.binary.write_bytes(b"local copy")
        self.entry["compiler"]["executableSha256"] = compiler.file_digest(self.binary)
        rebuild.write(self.path, self.payload)
        with self.assertRaisesRegex(ValueError, "wrong release manifest"):
            self.verify()
        self.command.assert_not_called()

    def test_matching_version_with_a_different_source_is_rejected(self):
        self.command.return_value = SimpleNamespace(stdout=json.dumps({**self.info, "sourceId": "b" * 64}))
        with self.assertRaisesRegex(ValueError, "build information"):
            self.verify()

    def test_target_must_be_present_in_the_manifest(self):
        self.host = "aarch64-unknown-linux-gnu"
        with self.assertRaisesRegex(ValueError, "unexpected Rust compiler release"):
            self.verify()
        self.command.assert_not_called()


class CandidateInput(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.kit = Path(temporary.name)
        self.host = "x86_64-unknown-linux-gnu"
        self.enterContext(patch.object(release.portable, "SUFFIX", ""))
        self.files = {"Main.fai": "b" * 64}
        self.host_id = "c" * 64
        self.enterContext(patch.object(compiler, "source_id", return_value=self.host_id))
        self.sdk = {"compiler": {"sourceId": self.host_id, "toolBuildId": "d" * 64},
                    "files": {"std/core/Prelude.fai": "e" * 64}}
        self.enterContext(patch.object(release.bootstrap, "validate_sdk", return_value=self.sdk))
        self.enterContext(patch.object(rebuild, "inventory", return_value={"core/Prelude.fai": "e" * 64}))
        self.manifest = {"schemaVersion": 1, "target": self.host, "sdk": "f" * 64,
                         "hostToolBuildId": "d" * 64, "sources": rebuild.digest([self.host_id, self.files])}
        for name, path in (("client", "bin/fai"), ("compiler", "libexec/fai-compiler"),
                           ("adapter", "libexec/fai-clif-adapter")):
            file = self.kit / path
            file.parent.mkdir(exist_ok=True)
            file.write_text(name)
            self.manifest[name] = compiler.file_digest(file)
        index = self.kit / "candidate.json"
        rebuild.write(index, self.manifest)
        identity = compiler.file_digest(index)
        info = {"toolBuildId": identity, "backendBuildId": identity, "target": self.host,
                "sourceId": self.manifest["sources"]}
        self.command = self.enterContext(patch.object(release.portable, "command"))
        self.command.return_value = SimpleNamespace(stdout=json.dumps(info))

    def verify(self):
        return release.installed(self.kit, self.host, self.files)

    def test_candidate_binds_the_compiler_source_and_sdk(self):
        self.assertEqual(self.verify()[-1], self.manifest)

    def test_different_standard_library(self):
        self.sdk["files"]["std/core/Prelude.fai"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "standard sources"):
            self.verify()
        self.command.assert_not_called()

    def test_different_source_at_the_same_revision(self):
        self.files["Main.fai"] = "9" * 64
        with self.assertRaisesRegex(ValueError, "SDK sources"):
            self.verify()
        self.command.assert_not_called()

    def test_different_installed_adapter(self):
        (self.kit / "libexec/fai-clif-adapter").write_bytes(b"different")
        with self.assertRaisesRegex(ValueError, "candidate executables"):
            self.verify()
        self.command.assert_not_called()

    def test_an_older_checkout_cannot_supply_the_host(self):
        with patch.object(compiler, "source_id", return_value="0" * 64):
            with self.assertRaisesRegex(ValueError, "SDK sources"):
                self.verify()
        self.command.assert_not_called()


class Convergence(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.files = [Path(temp.name) / name for name in ("one", "two", "three", "pinned", "control")]
        for file, data in zip(self.files, (b"released", b"compiler", b"compiler", b"seeded", b"compiler"),
                              strict=True):
            file.write_bytes(data)
        first, second, _, pinned, _ = self.files
        self.two = {"producer": compiler.file_digest(first), "target": "linux", "sdk": "sdk",
                    "adapter": "adapter", "executable": compiler.file_digest(second),
                    "objects": {"M.run": "native"}, "snapshot": "typed", "linker": "linker",
                    "observations": {"work": "same"}}
        self.three = {**self.two, "producer": self.two["executable"]}
        self.control = {**self.two, "producer": compiler.file_digest(pinned)}

    def compare(self):
        release.converged(*self.files, self.two, self.three, self.control, {"adapter": "adapter", "sdk": "sdk"})

    def test_first_generation_may_depend_on_its_producer(self):
        self.compare()

    def test_the_control_must_have_its_own_producer(self):
        self.control["producer"] = self.two["producer"]
        with self.assertRaisesRegex(ValueError, "converge"):
            self.compare()

    def test_control_object_map_cannot_be_omitted(self):
        self.control["objects"] = {}
        with self.assertRaisesRegex(ValueError, "objects"):
            self.compare()

    def test_matching_digests_do_not_excuse_changed_binary_bytes(self):
        self.files[-1].write_bytes(b"stale")
        with self.assertRaisesRegex(ValueError, "converge"):
            self.compare()
