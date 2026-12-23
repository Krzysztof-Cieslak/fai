"""Exercise the first-class return interpreter independently of either compiler."""

import hashlib
from pathlib import Path
import struct
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_bridges as bridges
import bootstrap_cases as cases
from bootstrap_observations import Difference
from bootstrap_rebuild import digest


class ReturnBridge(unittest.TestCase):
    def setUp(self):
        prefix = "ff_" + hashlib.sha256(b"M.make").hexdigest() + "_"
        self.direct = {"name": prefix + "v_t20", "params": ["i64"], "returns": ["i64"] * 3, "tail": True}
        self.closure = {"name": prefix + "closure", "align": 8, "writable": False, "export": True,
                        "relocations": [[8, "FAI_CLOSURE_DESC"], [24, prefix + "value"]],
                        "bytes": list(struct.pack("<6Q", 1 << 38, 0, 48, 0, 1, 0))}
        self.blocks = [
            {"params": ["i64"] * 2,
             "ops": [{"load": ["i64", 1, 0]}, {"call": [self.direct["name"], [2]]},
                     {"const": ["i64", 0]}, {"bin": ["eq", 5, 6]}],
             "exit": {"branch": [7, [1, [3, 4, 5]], [2, [3, 5]]]}},
            {"params": ["i64"] * 3,
             "ops": [{"const": ["i64", -8070450532247928831]}, {"call": ["fai_make_compact2", [3, 0, 1]]}],
             "exit": {"jump": [2, [4, 2]]}},
            {"params": ["i64"] * 2,
             "ops": [{"imm": ["shl", 1, 40]}, {"imm": ["or", 2, -8646911284551352319]},
                     {"call": ["fai_make_compact1", [3, 0]]}],
             "exit": {"return": [4]}},
        ]
        self.wrapper = {"signature": {"name": prefix + "value", "params": ["i64", "i64"], "returns": ["i64"]},
                        "export": False, "slots": [], "blocks": self.blocks}
        self.batch = {"target": "x86_64-unknown-linux-gnu", "data": [self.closure],
                      "functions": [{"signature": self.direct, "export": True}, self.wrapper],
                      "imports": [{"name": "fai_make_compact1", "params": ["i64"] * 2, "returns": ["i64"]},
                                  {"name": "fai_make_compact2", "params": ["i64"] * 3, "returns": ["i64"]}]}
        self.shape = {"arguments": ["word"], "borrowed": [False], "reuse": None, "result": ["result", 2, 0]}
        self.value = {"id": ["M", "make"], "entry": {"signature": self.shape}}
        self.typed = {"id": ["M", "make"], "source": {"signature": [1]}}
        self.abi = {"params": ["Uniform"], "ret": {"TaggedResult": [2, 0]}, "register_abi": True}
        self.request = {"kind": "abi", "name": "make", "library": "sdk", "focus": "M.fai",
                        "origin": "crates/fai-core/src/abi.rs", "test": "abi::pair", "query": True,
                        "files": [["M.fai", "module M\nlet make x = Ok (x, x)\n"]], "expected": self.abi}
        self.case = {k: v for k, v in self.request.items() if k != "query"}
        self.case["kind"] = "valueBridge"

    def evidence(self):
        return {"owned": digest(self.value), "batch": digest(self.batch), "typed": digest(self.typed),
                "object": "a" * 64, "worker": "b" * 64, "blocks": 1,
                "bridge": {"batch": self.batch, "definition": self.value, "typed": self.typed}}

    def verify(self):
        return bridges.verify(self.case, self.evidence())

    def test_both_tags_reconstruct_their_payloads(self):
        self.assertEqual(self.verify(), {"valueBridge": 1, "bridgePaths": 2, "bridgeBlocks": 3})

    def test_both_record_widths_use_their_own_lanes(self):
        (_, ok), (_, error) = bridges.results({"TaggedResult": [2, 3]})
        self.assertEqual(ok, ("cell", 0, ("cell", 0, ("lane", 0), ("lane", 1))))
        self.assertEqual(error, ("cell", 1, ("cell", 0, ("lane", 0), ("lane", 1), ("lane", 2))))

    def test_uniform_pair_passes_both_independent_words(self):
        [(lanes, expected)] = bridges.results({"Spread": ["Uniform", "Uniform"]})
        self.assertEqual([*expected], ["cell", 0, *lanes])
        self.assertNotEqual(lanes[0], lanes[1])

    def test_correct_lane_count_cannot_hide_an_argument_substitution(self):
        self.blocks[0]["ops"][1]["call"][1] = [0]
        with self.assertRaisesRegex(Difference, "direct call arguments"):
            self.verify()

    def test_wrong_closure_target(self):
        self.closure["relocations"][1][1] = self.direct["name"]
        with self.assertRaisesRegex(Difference, "static closure"):
            self.verify()

    def test_wrong_source_arity(self):
        self.typed["source"]["signature"] = [2]
        with self.assertRaisesRegex(ValueError, "direct source entry"):
            self.verify()

    def test_missing_input_slot(self):
        self.blocks[0]["ops"][0]["load"][2] = 8
        with self.assertRaisesRegex(ValueError, "argument load"):
            self.verify()

    def test_unexecuted_error_arm_cannot_use_padding(self):
        self.blocks[0]["exit"]["branch"][2][1][0] = 4
        with self.assertRaisesRegex(Difference, "reconstructed value"):
            self.verify()

    def test_swapped_payload_lanes(self):
        self.blocks[1]["ops"][1]["call"][1] = [3, 1, 0]
        with self.assertRaisesRegex(Difference, "reconstructed value"):
            self.verify()

    def test_wrong_result_tag_shift(self):
        self.blocks[2]["ops"][0]["imm"][2] = 41
        with self.assertRaisesRegex(Difference, "reconstructed value"):
            self.verify()

    def test_wrong_owner_count(self):
        self.blocks[2]["ops"][1]["imm"][2] += 1
        with self.assertRaisesRegex(Difference, "compact header"):
            self.verify()

    def test_unreachable_extra_block(self):
        self.blocks.append(self.blocks[2])
        with self.assertRaisesRegex(ValueError, "unverified wrapper block"):
            self.verify()

    def test_cycle_in_alternative_path(self):
        self.blocks[0]["exit"]["branch"][2][0] = 0
        with self.assertRaisesRegex(ValueError, "cyclic wrapper"):
            self.verify()

    def test_missing_release_of_full_width_argument(self):
        shape = {"arguments": ["int"], "borrowed": [False], "reuse": 1}
        ops = [{"load": ["i64", 1, 0]}, {"call": ["fai_marshal_int", [2]]},
               {"const": ["i64", 0]}, {"call": ["direct", [4, 3]]}]
        block = {"params": ["i64"] * 2, "ops": ops, "exit": {"return": [5]}}
        imports = {"fai_marshal_int": {"name": "fai_marshal_int", "params": ["i64"], "returns": ["i64"]}}
        with self.assertRaisesRegex(Difference, "consumed scalar"):
            bridges.interpret([block], "direct", shape, imports, [("lane", 0)])

    def test_wrong_runtime_import_type(self):
        self.batch["imports"][0]["returns"] = ["f64"]
        with self.assertRaisesRegex(Difference, "bridge import"):
            self.verify()

    def test_relocated_batch_is_bound_to_its_digest(self):
        evidence = self.evidence()
        self.blocks[2]["ops"][0]["imm"][2] = 41
        with self.assertRaisesRegex(Difference, "retained bridge batch"):
            bridges.verify(self.case, evidence)

    def test_bridge_must_follow_the_same_definition_query(self):
        inputs = [{**self.request, "name": "other"}, self.case]
        rows = [{"kind": case["kind"], "input": digest(case), "assertions": {"abi": 1},
                 "evidence": {**self.evidence(), "answer": self.abi}} for case in inputs]
        test = {"status": "observed", "observations": rows, "queryAssertions": True}
        with self.assertRaisesRegex(ValueError, "same Rust ABI query"):
            cases.inventory({"fai-core": {"pair": inputs}}, {"fai-core": {"pair": test}})

    def test_query_without_wrapper_remains_partial(self):
        self.assertEqual(cases.classify([{"kind": "abi"}], [self.request]), "partial")
