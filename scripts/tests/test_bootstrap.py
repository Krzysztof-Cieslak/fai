"""Bootstrap identities are checked independently of the compiler being developed."""

import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap
import bootstrap_corpus


class SeedTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        (self.root / "scripts").mkdir()
        (self.root / "scripts/compiler-inputs.json").write_text(json.dumps({
            "schemaVersion": 1, "files": ["Cargo.lock", "lib.rs"],
            "trees": [], "ignoredDirectories": [], "ignoredSuffixes": [],
        }))
        (self.root / "lib.rs").write_text("fn main() {}")
        (self.root / "Cargo.lock").write_text(
            '[[package]]\nname = "cranelift-codegen"\nversion = "0.132.0"\n')
        (self.root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.96.0"\n')
        self.pin = {"rust": "1.96.0", "cranelift": "0.132.0",
                    "source-id": bootstrap.compiler.source_id(self.root),
                    "lock-sha256": bootstrap.compiler.file_digest(self.root / "Cargo.lock"),
                    "target": "x86_64-unknown-linux-gnu"}

    def test_exact_inputs(self):
        bootstrap.verify_sources(self.root, self.pin)

    def test_unexpected_source_content(self):
        (self.root / "lib.rs").write_text("fn main() { println!(); }")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "input identity"):
            bootstrap.verify_sources(self.root, self.pin)

    def test_unexpected_dependency(self):
        (self.root / "Cargo.lock").write_text("different")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "Cargo.lock"):
            bootstrap.verify_sources(self.root, self.pin)

    def test_mismatched_toolchain(self):
        self.pin["rust"] = "1.95.0"
        with self.assertRaisesRegex(bootstrap.BootstrapError, "Rust version"):
            bootstrap.verify_sources(self.root, self.pin)

    def test_mismatched_backend(self):
        self.pin["cranelift"] = "0.1.0"
        with self.assertRaisesRegex(bootstrap.BootstrapError, "Cranelift"):
            bootstrap.verify_sources(self.root, self.pin)

    def test_binary_probe_checks_actual_source(self):
        info = {"schemaVersion": 1, "sourceId": "stale"}
        with patch("subprocess.check_output", return_value=json.dumps(info)), \
                self.assertRaisesRegex(bootstrap.BootstrapError, "pinned inputs"):
            bootstrap.verify_binary(self.root / "fai", self.pin, "ci")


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
            "files": bootstrap.contents(self.root),
        }
        self.identity = self.save()

    def save(self):
        path = self.root / "manifest.json"
        bootstrap.write_json(path, self.metadata)
        return bootstrap.compiler.file_digest(path)

    def test_valid_sdk(self):
        self.assertEqual(bootstrap.validate_sdk(self.root, self.identity, "linux", "ci"),
                         self.metadata)

    def test_foreign_target(self):
        with self.assertRaisesRegex(bootstrap.BootstrapError, "incompatible"):
            bootstrap.validate_sdk(self.root, self.identity, "other", "ci")

    def test_wrong_abi(self):
        self.metadata["runtimeAbiVersion"] = 2
        with self.assertRaisesRegex(bootstrap.BootstrapError, "incompatible"):
            bootstrap.validate_sdk(self.root, self.save(), "linux", "ci")

    def test_missing_archive(self):
        (self.root / "lib/libfai_runtime.a").unlink()
        with self.assertRaisesRegex(bootstrap.BootstrapError, "checksums"):
            bootstrap.validate_sdk(self.root, self.identity, "linux", "ci")

    def test_unsigned_library_source(self):
        (self.root / "std/Fake.fai").write_text("module Fake")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "checksums"):
            bootstrap.validate_sdk(self.root, self.identity, "linux", "ci")

    def test_rewritten_manifest(self):
        self.metadata["nativeFlags"] = ["-lm"]
        self.save()
        with self.assertRaisesRegex(bootstrap.BootstrapError, "identity"):
            bootstrap.validate_sdk(self.root, self.identity, "linux", "ci")

    def test_symlink_with_identical_content(self):
        path = self.root / "std/core/Prelude.fai"
        path.unlink()
        path.symlink_to(self.root / "runtime-abi.json")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "symlink"):
            bootstrap.validate_sdk(self.root, self.identity, "linux", "ci")


class CorpusTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.left = self.root / "reference"
        self.right = self.root / "candidate"
        self.row = {"path": "lib/Unicode.fai", "sha256": "a" * 64,
                    "observation": {"tokens": [["String", 4, 11]]}}
        self.write(self.left, [self.row])

    def write(self, target, rows):
        header = {"schemaVersion": 1, "compiler": target.name}
        target.write_text("".join(json.dumps(x) + "\n" for x in [header, *rows]))

    def test_different_producers_same_result(self):
        self.write(self.right, [self.row])
        self.assertEqual(bootstrap_corpus.compare(self.left, self.right), 1)

    def test_located_token_mismatch(self):
        self.row["observation"]["tokens"][0][2] = 10
        self.write(self.right, [self.row])
        with self.assertRaisesRegex(ValueError, r"lib/Unicode.fai.*tokens\[0\]\[2\]"):
            bootstrap_corpus.compare(self.left, self.right)

    def test_mismatched_source(self):
        self.write(self.right, [{**self.row, "sha256": "b" * 64}])
        with self.assertRaisesRegex(ValueError, "sha256"):
            bootstrap_corpus.compare(self.left, self.right)

    def test_duplicate_input(self):
        self.write(self.right, [self.row] * 2)
        with self.assertRaisesRegex(ValueError, "unique"):
            bootstrap_corpus.compare(self.left, self.right)

    def test_missing_observations(self):
        self.write(self.right, [])
        with self.assertRaisesRegex(ValueError, "empty"):
            bootstrap_corpus.compare(self.left, self.right)

    def test_distinguish_false_from_zero(self):
        self.assertIsNotNone(bootstrap_corpus.difference(False, 0))

    def test_utf8_discovery(self):
        for name in ("β.fai", "a b.fai"):
            (self.root / name).touch()
        with patch("subprocess.check_output", return_value="β.fai\0a b.fai\0".encode()):
            self.assertEqual(bootstrap_corpus.discover(self.root), ["a b.fai", "β.fai"])

    def test_generated_corpus_is_repeatable(self):
        cases = list(bootstrap_corpus.generated_sources())
        self.assertEqual(cases, list(bootstrap_corpus.generated_sources()))
        self.assertIn("", cases)
        self.assertTrue(any(len(case) > 10000 for case in cases))

    def test_candidate_failure_is_located(self):
        def fail(command, **kwargs):
            kwargs["stdout"].write(b'{"schemaVersion":1,"compiler":"fai-boot"}\n'
                                   b'{"path":"file.fai","error":"invalid UTF-8"}\n')
        with patch("subprocess.run", side_effect=fail), self.assertRaisesRegex(
                ValueError, "file.fai: invalid UTF-8"):
            bootstrap_corpus.run_candidate(self.root, "candidate", ["file.fai"], self.right)

    def test_incomplete_batch_is_rejected(self):
        def truncated(command, **kwargs):
            kwargs["stdout"].write(b'{"schemaVersion":1,"compiler":"fai-boot"}\n')
        with patch("subprocess.run", side_effect=truncated), self.assertRaises(ValueError):
            bootstrap_corpus.run_candidate(self.root, "candidate", ["file.fai"], self.right)


class ControlTests(unittest.TestCase):
    def setUp(self):
        self.rows = []
        for case, control in [("UniqueList", "no-reuse"), ("SharedList", "no-reuse"),
                              ("Scalars", "no-scalar-replacement"), ("Fusion", "no-fusion")]:
            for mode in ("enabled", control, "restored"):
                self.rows.append({"case": case, "mode": mode, "input": 8,
                                  "source": "fixture", "answer": 42,
                                  "allocations": 50 if mode == control else 0})

    def test_same_source_controls(self):
        bootstrap.validate_controls(self.rows)

    def test_disabled_control_must_change_allocations(self):
        self.rows[1]["allocations"] = 0
        with self.assertRaisesRegex(bootstrap.BootstrapError, "savings"):
            bootstrap.validate_controls(self.rows)

    def test_enabled_control_must_be_restored(self):
        self.rows[2]["allocations"] = 50
        with self.assertRaisesRegex(bootstrap.BootstrapError, "unstable"):
            bootstrap.validate_controls(self.rows)

    def test_source_changes_are_rejected(self):
        self.rows[1]["source"] = "different"
        with self.assertRaisesRegex(bootstrap.BootstrapError, "source"):
            bootstrap.validate_controls(self.rows)

    def test_missing_control(self):
        with self.assertRaisesRegex(bootstrap.BootstrapError, "incomplete"):
            bootstrap.validate_controls(self.rows[1:])
