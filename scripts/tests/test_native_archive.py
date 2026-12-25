"""The runtime link inputs are content-addressable independently of the Cargo target tree."""

import json
from pathlib import Path
import sys
import tempfile
import unittest
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import compiler
import native_archive as native


class ArchiveTests(unittest.TestCase):
    target = "x86_64-unknown-linux-gnu"

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.bundle = self.root / "runtime.zip"
        self.inputs = self.root / "inputs"
        self.runtime = self.root / native.archive_name(self.target)
        self.runtime.write_bytes(b"runtime")
        self.metadata = {"target": self.target, "profile": "ci", "nativeFlags": ["-la", "-lb"]}

    def unpack(self):
        return native.extract(self.bundle, self.inputs, self.target, "ci")

    def test_raw_import_search_order_and_exact_archive_are_preserved(self):
        first, second = self.root / "z", self.root / "a"
        first.mkdir()
        second.mkdir()
        (first / "windows.lib").write_bytes(b"first")
        (second / "windows.lib").write_bytes(b"other")
        (second / "object.c").write_text("ignored")
        native.pack(self.bundle, self.runtime, [first, second], self.metadata)
        self.assertEqual(self.unpack(), {**self.metadata, "directories": ["native/0", "native/1"]})
        self.assertEqual((self.inputs / "native/0/windows.lib").read_bytes(), b"first")
        self.assertEqual((self.inputs / "native/1/windows.lib").read_bytes(), b"other")
        self.assertFalse((self.inputs / "native/1/object.c").exists())
        self.assertEqual((self.inputs / "lib" / self.runtime.name).read_bytes(), b"runtime")

    def test_link_flags_include_repetitions_and_follow_cargo_order(self):
        output = [
            {"reason": "build-script-executed", "linked_paths": [
                "native=one", "dependency=dep", "framework=apple", "native=two", "all=one", "bare"]},
            {"reason": "compiler-message", "message": {"message": "native-static-libs: -la -lb -la"}},
        ]
        wire = "\n".join(map(json.dumps, output)).encode()
        self.assertEqual(native.link_inputs(wire, b""),
                         (["-la", "-lb", "-la"], [Path("one"), Path("two"), Path("bare")]))

    def test_rustc_stderr_note(self):
        self.assertEqual(native.link_inputs(b"", b"note: native-static-libs: kernel32.lib\r\n"),
                         (["kernel32.lib"], []))

    def test_missing_note_fails_before_link(self):
        with self.assertRaisesRegex(compiler.BundleError, "native-static-libs"):
            native.link_inputs(b"", b"")

    def test_conflicting_link_orders_are_rejected(self):
        with self.assertRaisesRegex(compiler.BundleError, "native-static-libs"):
            native.link_inputs(b"", b"native-static-libs: -lc -lm\nnative-static-libs: -lm -lc")

    def test_wrong_profile(self):
        native.pack(self.bundle, self.runtime, [], {**self.metadata, "profile": "release"})
        with self.assertRaisesRegex(compiler.BundleError, "platform"):
            self.unpack()

    def test_outside_destination(self):
        with zipfile.ZipFile(self.bundle, "w") as archive:
            archive.writestr("../outside.lib", b"ignored")
        with self.assertRaisesRegex(compiler.BundleError, "entry"):
            self.unpack()
        self.assertFalse((self.root / "outside.lib").exists())

    def test_wrong_runtime_name(self):
        with zipfile.ZipFile(self.bundle, "w") as archive:
            archive.writestr("lib/fai_runtime.lib", b"other")
        with self.assertRaisesRegex(compiler.BundleError, "entry"):
            self.unpack()

    def test_instrumentation_is_explicit(self):
        self.assertNotIn("--features", native.command(self.target, "output"))
        self.assertIn("allocation-stats", native.command(self.target, "output", True))
