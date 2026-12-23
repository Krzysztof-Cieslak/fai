"""A passing source and a passing worker must refer to the same inline contract."""

from copy import deepcopy
import gzip
import hashlib
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_contract_images as images
from bootstrap_observations import Difference
import bootstrap_rebuild as rebuild
import compiler


class Selection(unittest.TestCase):
    def setUp(self):
        self.file = "M.fai"
        self.name = "contracts::passing_contract_run_is_clean"
        self.data = {"transport": "contracts", "config": {"seed": 0, "trials": 100, "maxSize": 100},
                     "mode": "default", "selected": [self.file], "focus": self.file,
                     "files": {self.file: "module M\nexample: true"}, "standard": {"<std>/core/Prelude.fai": "a" * 64}}
        self.site = [self.file, 0, "example", "passed", 0, 100, 100]
        self.row = {"input": self.data, "contracts": [self.site], "ok": True, "passed": 1,
                    "total": 1, "leaked": 0, "notRun": 0}

    def verify(self):
        return images.entries(self.name, self.row)

    def test_selected_site(self):
        self.assertEqual(self.verify(), {("M.fai", 0, "example")})

    def test_an_unselected_module_cannot_supply_an_answer(self):
        self.site[0] = "<std>/core/Prelude.fai"
        with self.assertRaisesRegex(ValueError, "incomplete contract"):
            self.verify()

    def test_a_disk_file_cannot_supply_an_sdk_source(self):
        self.data["files"]["<std>/core/Prelude.fai"] = "module Prelude"
        with self.assertRaisesRegex(ValueError, "invalid contract selection"):
            self.verify()

    def test_missing_first_ordinal_is_rejected(self):
        self.site[1] = 1
        with self.assertRaisesRegex(ValueError, "incomplete contract"):
            self.verify()

    def test_duplicate_ordinal_is_rejected(self):
        self.row.update(total=2, passed=2, contracts=[self.site, self.site])
        with self.assertRaisesRegex(ValueError, "incomplete contract"):
            self.verify()

    def test_generated_corpus_preserves_its_lower_trial_count(self):
        self.name = "contracts::generated_corpus_contracts_pass"
        with self.assertRaisesRegex(Difference, "generator settings"):
            self.verify()
        self.site[5] = self.data["config"]["trials"] = 16
        self.assertEqual(len(self.verify()), 1)

    def test_worker_cannot_change_the_seed(self):
        self.site[4] = 42
        with self.assertRaisesRegex(ValueError, "incomplete contract"):
            self.verify()

    def test_false_is_not_a_seed(self):
        self.site[4] = False
        with self.assertRaisesRegex(ValueError, "incomplete contract"):
            self.verify()

    def test_even_one_live_cell_fails_the_case(self):
        self.row["leaked"] = 1
        with self.assertRaisesRegex(ValueError, "leaking contract"):
            self.verify()

    def test_a_failure_cannot_be_hidden_by_the_pass_count(self):
        self.site[3] = "failed"
        with self.assertRaisesRegex(ValueError, "incomplete contract"):
            self.verify()

    def test_a_missing_zero_contract_source_is_detected(self):
        with self.assertRaisesRegex(ValueError, "partial corpus"):
            images.validate("contracts::full_corpus_report", [self.row])

    def test_empty_library_file_is_still_selected(self):
        file = "<std>/core/Prelude.fai"
        row = {**self.row, "input": {**self.data, "focus": file, "selected": [file]},
               "total": 0, "passed": 0, "contracts": []}
        images.validate("contracts::full_corpus_report", [row, self.row])
        self.assertEqual(images.selection({**self.data, "selected": [file, self.file]}), "0:Prelude,1:0")

    def test_named_sample_keeps_its_own_execution_path(self):
        self.data["standard"] = {}
        self.data["files"]["NamedTests.fai"] = "module NamedTests\nlet tests = Test.describe \"demo\" []"
        named = {**self.row, "input": {**self.data, "focus": "NamedTests.fai", "selected": ["NamedTests.fai"]},
                 "total": 0, "passed": 0, "contracts": []}
        images.validate("contracts::full_corpus_report", [self.row, named])
        named.update(total=1, passed=1, contracts=[["NamedTests.fai", *self.site[1:]]])
        with self.assertRaisesRegex(ValueError, "named tests counted"):
            images.validate("contracts::full_corpus_report", [self.row, named])

    def test_an_algorithm_has_both_suite_and_workload(self):
        main = {"input": {k: self.data[k] for k in ("mode", "files", "focus", "standard")}, "exit": 0}
        name = "algorithms::fib_sample_is_valid"
        self.assertEqual(images.selection_rows(name, [self.row, main]), [main])
        with self.assertRaisesRegex(ValueError, "followed by its main"):
            images.selection_rows(name, [self.row])
        changed = deepcopy(main)
        changed["input"]["files"][self.file] += "\nlet fake = 42"
        with self.assertRaisesRegex(Difference, "algorithm source"):
            images.selection_rows(name, [self.row, changed])


class ImageIdentity(unittest.TestCase):
    def setUp(self):
        self.dir = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.path = self.dir / "index.json"
        self.subject = "M.$forall0"
        self.signature = {"name": "ff_" + hashlib.sha256(b"M.$check$$forall0").hexdigest() + "_b_v",
                          "params": ["i64"], "returns": ["i64"]}
        self.cell = {"name": "program_entry_cell", "export": True, "writable": False,
                     "relocations": [[8, "FAI_CLOSURE_DESC"], [24, "program_entry"]]}
        self.call = {"call": [self.signature["name"], [2]]}
        entry = {"signature": {"name": "program_entry"}, "blocks": [{"ops": [self.call]}]}
        launcher = {"data": [self.cell, {**self.cell, "name": "program_builder_cell"}],
                    "functions": [entry], "imports": [self.signature]}
        self.function = {"signature": self.signature.copy(), "export": True}
        self.program = {"version": 1, "entry": "program_entry_cell", "builder": "program_builder_cell",
                        "concurrent": False, "libraries": [], "arguments": [],
                        "units": [launcher, {"functions": [self.function]}]}
        self.digest = images.emit(self.program, self.subject, self.dir)
        self.item = {"file": "M.fai", "ordinal": 0, "kind": "forall",
                     "subject": self.subject, "sha256": self.digest}

    def verify(self):
        rebuild.write(self.path, [self.item])
        record = {"contracts": 1, "image": compiler.file_digest(self.path)}
        images.verify(record, {("M.fai", 0, "forall")}, self.path)

    def test_reopen_one_actual_worker(self):
        self.verify()
        self.assertEqual(images.emit(self.program, self.subject, self.dir), self.digest)

    def test_cannot_relabel_another_module(self):
        self.item["subject"] = "Other.$forall0"
        with self.assertRaisesRegex(ValueError, "contract image identity"):
            self.verify()

    def test_swapping_valid_compiled_images_is_rejected(self):
        self.call["call"][0] = "ff_" + hashlib.sha256(b"M.$check$$forall1").hexdigest() + "_b_v"
        with self.assertRaisesRegex(ValueError, "another contract"):
            images.validate_program(self.program, self.subject)

    def test_detached_test_entry_is_rejected(self):
        self.cell["relocations"][1][1] = "program_builder"
        with self.assertRaisesRegex(Difference, "relocation"):
            images.validate_program(self.program, self.subject)

    def test_runner_requires_the_imported_argument_types(self):
        self.function["signature"]["params"] = ["f64"]
        with self.assertRaisesRegex(Difference, "compiled contract entry"):
            images.validate_program(self.program, self.subject)

    def test_compiled_bytes_are_hashed_after_decompression(self):
        (self.dir / (self.digest + ".gz")).write_bytes(gzip.compress(b"{}"))
        with self.assertRaisesRegex(Difference, "image bytes"):
            self.verify()

    def test_missing_image_is_not_a_passing_contract(self):
        (self.dir / (self.digest + ".gz")).unlink()
        with self.assertRaisesRegex(ValueError, "non-regular input"):
            self.verify()
