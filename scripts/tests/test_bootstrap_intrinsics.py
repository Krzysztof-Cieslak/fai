"""Bind private native assertions to the fixed test driver and both code encodings."""

from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cases as cases
import bootstrap_intrinsics as probes
from bootstrap_observations import Difference


class IdentityTests(unittest.TestCase):
    def setUp(self):
        self.source = "module M\nlet read s i = Prim.stringByteAt s i\n"
        self.case = {"files": [["M.fai", self.source]], "library": "fixture",
                     "name": "read", "kind": "instructions", "focus": "M.fai",
                     "expected": [{}, False, False]}

    def test_only_the_module_name_is_relocated(self):
        actual = probes.key(self.case)
        compiled = "module TextCells\nlet read s i = Prim.stringByteAt s i\n"
        self.assertEqual(actual, (probes.digest(self.source), probes.digest(compiled), "read"))

    def test_source_movement_changes_both_bindings(self):
        before = probes.key(self.case)
        self.case["files"][0][1] = self.source.replace("\nlet", "\n\nlet")
        after = probes.key(self.case)
        self.assertNotEqual(before[0], after[0])
        self.assertNotEqual(before[1], after[1])

    def test_cannot_change_ordinary_user_input_into_a_probe(self):
        self.case["library"] = "sdk"
        with self.assertRaisesRegex(ValueError, "identity"):
            probes.key(self.case)

    def test_fixture_is_never_written_to_a_source_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "unprivileged"):
                cases.write_inputs(Path(tmp), self.case)
            self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_worker_mode_cannot_be_silently_ignored(self):
        self.case["expected"][2] = True
        with self.assertRaisesRegex(ValueError, "settings"):
            probes.key(self.case)

    def test_disallow_partial_module_name_matches(self):
        self.case["files"][0][1] = self.source.replace("M\n", "Main\n")
        with self.assertRaisesRegex(ValueError, "identity"):
            probes.key(self.case)

    def test_native_object_case_has_no_source_privileges(self):
        case = {"kind": "nativeObject", "name": "entry", "files": [["target", "aarch64-pc-windows-msvc"]],
                "focus": "target", "library": "object", "query": True}
        self.assertTrue(probes.coff_case(case))
        self.assertFalse(probes.coff_case({**case, "library": "sdk"}))
        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "unprivileged"):
            cases.write_inputs(Path(tmp), case)

    def test_an_extra_file_is_not_an_object_observation(self):
        case = {"kind": "nativeObject", "name": "entry", "focus": "target", "library": "object",
                "query": True, "files": [["target", "aarch64-pc-windows-msvc"], ["extra", "contents"]]}
        self.assertFalse(probes.coff_case(case))

    def test_only_the_reviewed_coff_target_can_be_replayed(self):
        case = {"kind": "nativeObject", "name": "entry", "files": [["target", "x86_64-pc-windows-msvc"]],
                "focus": "target", "library": "object", "query": True}
        self.assertFalse(probes.coff_case(case))


class ImageTests(unittest.TestCase):
    def setUp(self):
        startup = {"settings": {"pic": True}, "imports": [],
                   "data": [{"name": "program_entry_cell", "export": False},
                            {"name": "program_builder_cell", "export": False}]}
        worker = {"settings": {"pic": True}, "functions": [{"op": 1}]}
        aot = {"$launcher": startup, "TextCells.main": worker}
        units = deepcopy(list(aot.values()))
        for unit in units:
            unit["settings"]["pic"] = False
        for item in units[0]["data"]:
            item["export"] = True
        self.row = {"aot": aot, "jit": {"version": 1, "units": units, "entry": "program_entry_cell",
                                       "builder": "program_builder_cell", "concurrent": False,
                                       "libraries": [], "arguments": []}}

    def test_match_native_body_across_relocation_and_startup_changes(self):
        probes.agree(self.row)

    def test_altered_instruction_fails(self):
        self.row["jit"]["units"][1]["functions"][0]["op"] = 2
        with self.assertRaisesRegex(Difference, "TextCells.main"):
            probes.agree(self.row)

    def test_an_external_library_is_disallowed(self):
        self.row["jit"]["libraries"].append("lib")
        with self.assertRaisesRegex(ValueError, "image"):
            probes.agree(self.row)

    def test_scheduler_must_match_the_native_launcher(self):
        self.row["jit"]["concurrent"] = True
        with self.assertRaisesRegex(Difference, "scheduling"):
            probes.agree(self.row)

    def test_a_missing_body_cannot_be_ignored(self):
        self.row["jit"]["units"].pop()
        with self.assertRaises(ValueError):
            probes.agree(self.row)

    def test_names_must_be_in_the_same_order(self):
        self.row["jit"]["units"].reverse()
        with self.assertRaisesRegex(Difference, "instructions"):
            probes.agree(self.row)
