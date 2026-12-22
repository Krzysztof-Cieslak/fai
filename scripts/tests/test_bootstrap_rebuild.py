"""Fail-closed checks for isolated generation comparisons."""

from copy import deepcopy
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_rebuild as rebuild
import bootstrap_sandbox as isolation


class SandboxTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def test_cache_must_be_empty(self):
        (self.root / "stale").write_bytes(b"cache")
        with self.assertRaisesRegex(ValueError, "fresh"):
            isolation.ensure_empty(self.root)

    def test_unexpected_rust_program(self):
        (self.root / "exec.1").write_text('execve("/usr/bin/cargo", ["cargo"], []) = 0\n')
        with self.assertRaisesRegex(ValueError, "unexpected executable"):
            isolation.processes(self.root, {"/host/compiler"})

    def test_missing_execution_trace(self):
        with self.assertRaisesRegex(ValueError, "empty"):
            isolation.processes(self.root, set())

    def test_partial_execution_trace(self):
        (self.root / "exec.1").write_text('execve("/host/compiler", ["compiler"] <unfinished ...>\n')
        with self.assertRaisesRegex(ValueError, "unaccounted"):
            isolation.processes(self.root, {"/host/compiler"})

    def test_trace_preserves_each_argument_and_its_position(self):
        (self.root / "exec.1").write_text(
            'execve("/host/compiler", ["/host/compiler", "program", "/src/More data.fai"], '
            '["HOME=/tmp"]) = 0\n')
        self.assertEqual(isolation.requests(self.root, "/host/compiler"),
                         [["program", "/src/More data.fai"]])

    def test_reject_truncated_argument_vectors(self):
        (self.root / "exec.1").write_text(
            'execve("/host/compiler", ["/host/compiler", "program", ...], []) = 0\n')
        with self.assertRaises(ValueError):
            isolation.requests(self.root, "/host/compiler")

    def test_reject_trace_link(self):
        (self.root / "exec.1").symlink_to("missing")
        with self.assertRaisesRegex(ValueError, "invalid execution log"):
            isolation.processes(self.root, {"/host/compiler"})

    def test_extra_link_input(self):
        layout = self.root / "link.map"
        layout.write_text("LOAD /out/one.o\nLOAD /out/old.o\nLOAD /sdk/lib/libfai_runtime.a\n")
        with self.assertRaisesRegex(ValueError, "linked objects"):
            isolation.linked_inputs(layout, ["/out/one.o"], isolation.Linker({}, (), (), {}), {})

    def test_system_input_order(self):
        layout = self.root / "link.map"
        layout.write_text("LOAD /usr/lib/two.o\nLOAD /usr/lib/one.o\n")
        linker = isolation.Linker({}, (), ("/usr/lib/one.o", "/usr/lib/two.o"), {})
        with self.assertRaisesRegex(ValueError, "library order"):
            isolation.linked_inputs(layout, [], linker, {})

    def test_undeclared_sdk_input(self):
        layout = self.root / "link.map"
        layout.write_text("LOAD /sdk/lib/libfai_runtime.a\nLOAD /sdk/lib/old.a\n")
        with self.assertRaisesRegex(ValueError, "unexpected SDK"):
            isolation.linked_inputs(layout, [], isolation.Linker({}, (), (), {}),
                                    {"files": {"lib/libfai_runtime.a": "abc"}})

    def test_symlink_in_sources(self):
        (self.root / "Main.fai").symlink_to("missing")
        with self.assertRaisesRegex(ValueError, "symlink"):
            rebuild.inventory(self.root)

    def test_parent_link_escape(self):
        with self.assertRaisesRegex(ValueError, "invalid sandbox"):
            rebuild.safe_file(self.root, "/out/../cache/input")

    def test_malformed_source_inventory(self):
        with self.assertRaisesRegex(ValueError, "missing compiler entry"):
            rebuild.source_args({"Other.fai": "sha"})


class ComparisonTests(unittest.TestCase):
    def setUp(self):
        item = {"instructions": "clif", "object": "object", "objectBytes": 500,
                "abi": ["i64"], "exports": ["entry"]}
        observed = {"signatures": "types", "locals": "locals", "diagnostics": [], "work": "work",
                    "objects": {"Main.main": item}, "linkedInputs": ["main.o"], "executable": "elf"}
        self.original = {"sources": {"Main.fai": "src"}, "sdk": "sdk", "adapter": "clif",
                         "linker": {}, "mode": "default", "producer": "seed-built",
                         "output": observed, "snapshot": {"owned": "rc", "typed": "core"}}
        self.changed = deepcopy(self.original)

    def test_producer_can_differ(self):
        self.changed["producer"] = "self-built"
        rebuild.same_build(self.original, self.changed)

    def test_changed_abi(self):
        self.changed["output"]["objects"]["Main.main"]["abi"] = ["f64"]
        with self.assertRaisesRegex(ValueError, "abi differs"):
            rebuild.same_build(self.original, self.changed)

    def test_object_changed_despite_equal_executable(self):
        self.changed["output"]["objects"]["Main.main"]["object"] = "different"
        with self.assertRaisesRegex(ValueError, "object differs"):
            rebuild.same_build(self.original, self.changed)

    def test_missing_reachable_definition(self):
        self.changed["output"]["objects"].clear()
        with self.assertRaisesRegex(ValueError, "reachable definitions"):
            rebuild.same_build(self.original, self.changed)

    def test_modified_ownership(self):
        self.changed["snapshot"]["owned"] = "different"
        with self.assertRaisesRegex(ValueError, "ownership snapshot"):
            rebuild.same_build(self.original, self.changed)

    def test_modified_inputs(self):
        self.changed["sources"]["Main.fai"] = "different"
        with self.assertRaisesRegex(ValueError, "input differs"):
            rebuild.same_build(self.original, self.changed)

    def test_omitted_slot(self):
        value = {"signature": [1], "types": ["a"], "terms": [[1, 0]], "locals": [[0, -1]]}
        with self.assertRaisesRegex(ValueError, "unknown type"):
            rebuild.validate_view("entry", value)

    def test_wrong_instruction_digest(self):
        row = {"typed": {"generatedBy": ["M", "f"]},
               "owned": {"id": ["M", "f$loop$2"], "entry": {"blocks": [1]}},
               "instructions": "other"}
        with self.assertRaisesRegex(ValueError, "emitted instructions"):
            rebuild.validate_core("M.f$loop$2", row, {"M.f": {}, "M.f$loop$2": {"instructions": "x"}})

    def test_repeated_slot(self):
        value = {"signature": [1], "types": ["a"], "terms": [[1, 0], [1, 0]], "locals": []}
        with self.assertRaisesRegex(ValueError, "repeated slot"):
            rebuild.validate_view("entry", value)

    def test_native_object_and_cache_payload_are_bound(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "out"
            directory.mkdir()
            batch = json.dumps({"version": 1, "target": "x86_64-unknown-linux-gnu",
                                "settings": {"optLevel": "speed", "pic": True}})
            (directory / "batch.json").write_text(batch)
            key = hashlib.sha256(f'["fai-object-v1","host",{batch}]'.encode()).hexdigest()
            obj = b"\x7fELF\x02\x01" + bytes(10) + b"\x01\x00\x3e\x00" + bytes(44)
            (directory / "result.o").write_bytes(obj)
            cache = directory.parent / "cache"
            cache.mkdir()
            (cache / key).write_bytes(bytes(32) + obj)
            item = {"name": "M.f", "memory": False, "hit": False, "object": "/out/result.o",
                    "key": key, "adapter": json.dumps({"ok": True, "version": 1,
                                                       "inputBytes": len(batch), "objectBytes": len(obj)})}
            with self.assertRaisesRegex(ValueError, "corrupt cached object"):
                rebuild.identify_object(directory, item, "host")
