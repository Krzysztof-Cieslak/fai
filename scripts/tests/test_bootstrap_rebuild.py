"""Fail-closed checks for isolated generation comparisons."""

from copy import deepcopy
import gzip
import hashlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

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


class SnapshotTests(unittest.TestCase):
    def setUp(self):
        self.expected = {"$launcher": {"instructions": "entry"}, "M.f": {"instructions": "body"}}
        self.start = b'{"schemaVersion":1,"ok":true,"count":1,"launcher":"entry"}\n'
        self.line = b'{"name": "M.f"}\n'

    def inspect(self, raw):
        with patch.object(rebuild, "validate_core", return_value={"moving": False}):
            return rebuild.inspect_snapshot(io.BytesIO(raw), self.expected)

    def test_even_equivalent_json_must_preserve_the_raw_stream(self):
        raw = self.start + self.line
        left = self.inspect(raw)
        right = self.inspect(raw.replace(b": ", b":"))
        self.assertEqual(left["definitions"], right["definitions"])
        self.assertEqual(left["sha256"], hashlib.sha256(raw).hexdigest())
        self.assertNotEqual(left["sha256"], right["sha256"])

    def test_repeated_ir_cannot_match_a_header(self):
        with self.assertRaisesRegex(ValueError, "repeated"):
            self.inspect(self.start + self.line + self.line)

    def test_truncated_stream_cannot_omit_an_object(self):
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.inspect(self.start)

    def test_the_launcher_is_bound_to_the_build(self):
        with self.assertRaisesRegex(ValueError, "header"):
            self.inspect(self.start.replace(b"entry", b"other") + self.line)

    def test_a_callers_result_origin_must_match_the_linked_definition(self):
        self.expected["M.g"] = {"instructions": "callee"}
        data = self.start.replace(b'"count":1', b'"count":2') + self.line + b'{"name":"M.g"}\n'
        with patch.object(rebuild, "validate_core", side_effect=[
                {"moving": False, "lenders": {"M.g": 0}}, {"moving": False, "offersLoan": 1}]):
            with self.assertRaisesRegex(ValueError, "origin differs"):
                rebuild.inspect_snapshot(io.BytesIO(data), self.expected)


class RetainedEntryTests(unittest.TestCase):
    def setUp(self):
        self.ordinary = {"arguments": ["word", "word"], "borrowed": [False, False],
                         "result": "word", "reuse": None}
        self.loan = dict(self.ordinary, borrowed=[True, False])
        self.owned = {"id": ["M", "read"], "lambdas": [],
                      "entry": {"signature": self.ordinary}, "alternate": {"signature": self.loan}}
        self.calls = {("M", "read"): self.ordinary, ("M", "read$retained"): self.loan}

    def read(self):
        return rebuild.retained_entry("M.read", self.owned, self.calls)

    def test_one_additional_word_is_borrowed(self):
        self.assertIs(self.read(), self.owned["alternate"])

    def test_ordinary_definition_needs_no_alternate(self):
        del self.owned["alternate"]
        del self.calls["M", "read$retained"]
        self.assertIsNone(self.read())

    def test_declared_loan_requires_a_body(self):
        del self.owned["alternate"]
        with self.assertRaisesRegex(ValueError, "missing or unexpected retained entry"):
            self.read()

    def test_alternate_cannot_change_a_second_argument(self):
        self.loan["borrowed"][1] = True
        with self.assertRaisesRegex(ValueError, "one additional word"):
            self.read()

    def test_a_scalar_cannot_supply_the_loan(self):
        self.ordinary["arguments"][0] = "int"
        with self.assertRaisesRegex(ValueError, "one additional word"):
            self.read()

    def test_changing_only_the_callers_mask_is_rejected(self):
        self.calls["M", "read$retained"] = dict(self.loan, borrowed=[False, True])
        with self.assertRaisesRegex(ValueError, "inconsistent retained call shape"):
            self.read()

    def test_a_reuse_parameter_cannot_also_be_borrowed(self):
        self.loan["reuse"] = self.ordinary["reuse"] = 2
        with self.assertRaisesRegex(ValueError, "inconsistent retained call shape"):
            self.read()

    def result_entry(self):
        self.ordinary.update(borrowed=[True, False], offersLoan=0)
        self.loan.update(borrowedFrom=0)
        self.calls["M", "read$borrowed0"] = self.calls.pop(("M", "read$retained"))
        for fn in ("entry", "alternate"):
            self.owned[fn].update(blocks=[{"exit": ["return", 2]}], parameters=[0, 1])

    def test_result_entry_preserves_parameters_and_releases(self):
        self.result_entry()
        self.assertIs(self.read(), self.owned["alternate"])

    def test_result_entry_cannot_move_a_release(self):
        self.result_entry()
        self.owned["alternate"]["blocks"][0]["steps"] = [["drop", 1]]
        with self.assertRaisesRegex(ValueError, "changed the computation"):
            self.read()

    def test_promised_result_entry_must_be_present(self):
        self.result_entry()
        del self.owned["alternate"]
        with self.assertRaisesRegex(ValueError, "missing or inconsistent result entry"):
            self.read()

    def test_result_entry_cannot_replace_the_ordinary_return(self):
        self.result_entry()
        self.ordinary["borrowedFrom"] = 0
        with self.assertRaisesRegex(ValueError, "ordinary entry must return an owner"):
            self.read()


class GenerationTests(unittest.TestCase):
    """Exercise the reader with synthetic traces; none of the files is executable."""
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        producer = self.root / "producer"
        adapter = self.root / "adapter"
        producer.write_bytes(b"producer")
        adapter.write_bytes(b"adapter")
        self.inputs = rebuild.Inputs(self.root / "sources", {"Main.fai": "input"}, self.root / "sdk",
                                      {"nativeFlags": []}, adapter, isolation.Linker({}, (), (), {}))
        tools, identity = rebuild.tool_identity(producer, adapter, self.inputs.sdk)
        header = b'{"schemaVersion":1,"ok":true,"count":0,"launcher":"entry"}\n'
        self.observed = {"objects": {"$launcher": {"instructions": "entry"}}}
        self.saved = {"identity": identity, "adapter": tools["adapter"], "producer": tools["compiler"],
                      "mode": "default", "sdk": "sdk", "sources": self.inputs.files, "linker": {},
                      "output": self.observed,
                      "snapshot": {"sha256": hashlib.sha256(header).hexdigest(), "definitions": {}}}
        for name, label, command in (
                ("build", "trace", self.inputs.command(identity)),
                ("core", "snapshotTrace", ["program", "snapshot", "default", "/sdk", "/src/Main.fai"])):
            directory = self.root / name
            (directory / "trace").mkdir(parents=True)
            (directory / "stderr").touch()
            tools = ["/host/compiler", "/usr/bin/bwrap"]
            self.saved[label] = {"tools": tools, "args": command}
            lines = [f'execve("{tool}", {json.dumps([tool, *command])}, []) = 0\n' for tool in tools]
            (directory / "trace/exec.1").write_text("".join(lines))
        rebuild.write(self.root / "build/stdout.json", {})
        (self.root / "core/stdout.jsonl.gz").write_bytes(gzip.compress(header))

    def verify(self):
        with patch.object(rebuild, "artifacts", return_value=(self.root / "binary", self.observed)), \
                patch.object(rebuild.subprocess, "run", side_effect=AssertionError("ran an archive tool")):
            return rebuild.verify_generation(self.inputs, self.root, self.root / "producer", self.saved)

    def test_replay_needs_no_software_from_the_archived_machine(self):
        self.assertEqual(self.verify(), self.root / "binary")

    def test_replacing_the_compiler_that_built_a_generation_fails(self):
        (self.root / "producer").write_bytes(b"another")
        with self.assertRaisesRegex(ValueError, "producer changed"):
            self.verify()

    def test_a_consistently_modified_trace_cannot_disguise_a_changed_source_list(self):
        path = self.root / "core/trace/exec.1"
        path.write_text(path.read_text().replace("Main.fai", "Other.fai"))
        self.saved["snapshotTrace"]["args"][-1] = "/src/Other.fai"
        with self.assertRaisesRegex(ValueError, "changed execution trace"):
            self.verify()

    def test_stderr_is_part_of_the_original_success_criteria(self):
        (self.root / "build/stderr").write_text("failed tool")
        with self.assertRaisesRegex(ValueError, "changed execution trace"):
            self.verify()

    def test_saved_projection_must_be_derived_from_the_actual_stream(self):
        self.saved["snapshot"]["definitions"]["M.f"] = {"projection": "other"}
        with self.assertRaisesRegex(ValueError, "ownership projection"):
            self.verify()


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
