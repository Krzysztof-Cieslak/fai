"""Object reader evidence binds symbol assertions to whole objects and their ownership."""

import hashlib
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from bootstrap_observations import Difference
import bootstrap_readers as readers
import bootstrap_rebuild as rebuild


class ObjectTests(unittest.TestCase):
    def setUp(self):
        self.symbol = "ff_" + hashlib.sha256(b"Factory.wrap").hexdigest() + "_r1v_v"
        header = bytes.fromhex("7f454c4602010100000000000000000001003e00") + bytes(44)
        self.obj = list(header + self.symbol.encode() + b"\0")
        self.case = {"files": [["F", "module Factory\nlet wrap x = Box x"]], "focus": "F", "name": "wrap",
                     "expected": [True, self.obj.copy()]}
        self.step = ["eval", 2, 1, ["make", 0], [0], "incoming"]
        self.shape = {"reuse": 1, "borrowed": [False], "arguments": ["word"], "result": "word"}
        self.owned = {"id": ["Factory", "wrap"], "entry": {"signature": self.shape,
                                                          "blocks": [{"steps": [self.step]}]}}
        self.ops = [{"const": ["i64", -(1 << 63) + (1 << 59) + 1]}, {"call": ["fai_reuse_compact1", [1, 2, 0]]}]
        self.entry = {"signature": {"name": self.symbol, "params": ["i64", "i64"], "returns": ["i64"]},
                      "export": True, "blocks": [{"ops": self.ops}]}
        batch = {"target": "x86_64-unknown-linux-gnu", "functions": [self.entry], "settings": {"pic": True}}
        self.view = {"batch": batch, "definition": self.owned, "typed": {"id": ["Factory", "wrap"]}}
        self.proof = {"blocks": 1, "object": hashlib.sha256(bytes(self.obj)).hexdigest(),
                      "worker": "a" * 64, "reader": self.view, "answer": [True, self.obj], "generated": {},
                      "batch": rebuild.digest(batch), "owned": rebuild.digest(self.owned),
                      "typed": rebuild.digest(self.view["typed"])}

    def inspect(self):
        item = {"input": rebuild.digest(self.case), "assertions": {"emittedObject": 1}, "evidence": self.proof}
        return readers.inspected(self.case, {"observations": [item]})

    def test_checked_one_slot_constructor(self):
        self.assertEqual(readers.construction(self.inspect(), (1, 0, 0), True), "fai_reuse_compact1")

    def test_swapping_the_object_after_emission_is_rejected(self):
        self.obj[-1] = 1
        with self.assertRaisesRegex(Difference, "supplied to libtest"):
            self.inspect()

    def test_native_mode_is_part_of_the_receipt(self):
        self.proof["answer"][0] = False
        with self.assertRaisesRegex(ValueError, "execution mode"):
            self.inspect()

    def test_emitting_a_different_subject_cannot_pass_a_negative_symbol_assertion(self):
        self.obj[-4] = 65
        self.proof["object"] = hashlib.sha256(bytes(self.obj)).hexdigest()
        with self.assertRaisesRegex(ValueError, "inspected native entry"):
            self.inspect()

    def test_replacing_a_definition_invalidates_ownership(self):
        self.step[5] = None
        with self.assertRaisesRegex(Difference, "inspected definition"):
            self.inspect()

    def test_a_control_cannot_use_the_normal_token_signature(self):
        with self.assertRaisesRegex(Difference, "storage class"):
            readers.construction(self.view, (1, 0, 0), False)

    def test_wrong_token_provenance(self):
        self.step[5] = ["recycled", 0]
        with self.assertRaisesRegex(Difference, "terminal constructor"):
            readers.construction(self.view, (1, 0, 0), True)

    def test_the_header_cannot_drop_its_owner(self):
        self.ops[0]["const"][1] -= 1
        with self.assertRaisesRegex(ValueError, "exact header"):
            readers.construction(self.view, (1, 0, 0), True)

    def test_a_spill_is_not_a_compact_call(self):
        self.ops.insert(0, {"stackStore": [0, 0, 0]})
        with self.assertRaisesRegex(ValueError, "in registers"):
            readers.construction(self.view, (1, 0, 0), True)

    def test_another_abi_may_not_supply_the_same_symbol(self):
        self.ops[-1]["call"][1].pop()
        with self.assertRaisesRegex(Difference, "native argument count"):
            readers.construction(self.view, (1, 0, 0), True)

    def test_non_byte_value(self):
        self.obj[11] = False
        with self.assertRaisesRegex(ValueError, "object bytes"):
            self.inspect()

    def test_linked_program_is_not_an_object(self):
        self.obj[16] = 2
        with self.assertRaisesRegex(ValueError, "relocatable object"):
            self.inspect()

    def test_unknown_failure_site_is_rejected(self):
        text = ("thread 'consume_fields::a_complete_pair_can_transfer' panicked at "
                "crates/fai-tests/bootstrap/../tests/consume_fields.rs:2:5:\n"
                'assertion failed: uses_take("pair", true)\n')
        source = 'fn a_different_test() {\n    assert!(uses_take("pair", true));\n}'
        with self.assertRaisesRegex(Difference, "reader name"):
            readers.failure_sites(text, {"consume_fields": source})

    def test_missing_failures_cannot_count_as_an_agreement(self):
        with self.assertRaisesRegex(Difference, "reviewed object differences"):
            readers.failure_sites("", {})
