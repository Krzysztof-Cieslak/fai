"""Reject unsupported or displaced facts and test the generated concrete witnesses."""

from copy import deepcopy
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_analysis as analysis
import bootstrap_bounds as bounds
from bootstrap_observations import Difference


def request(events, name="index l0 r1", *, witness=None, op="add"):
    test = "bounds::tests::fixture"
    if witness is not None:
        test = f"bounds::tests::proptests::guarded_wrapping_{op}_never_proves_an_invalid_index"
    return {"kind": "boundsProof", "name": name, "library": "bounds", "query": True, "test": test,
            "origin": "crates/fai-core/src/bounds.rs", "focus": "bounds.json",
            "files": [["bounds.json", json.dumps([events, witness])]]}


def wrapping(op, witness, offset):
    guards = ["IntGe r1 n0", "IntLt r2 n8"] if op == "add" else ["IntLe r1 n0", "IntGe r2 n0"]
    return request(["constant l0 8", f"bind 2 Int{op.capitalize()} r1 n{offset}",
                    f"bind 3 {guards[0]}", "guard r3 true", f"bind 4 {guards[1]}", "guard r4 true"],
                   "index l0 r2", witness=witness, op=op)


class BoundaryInputs(unittest.TestCase):
    def test_original_graph_does_not_see_the_test_value(self):
        self.assertEqual(analysis.frame(wrapping("add", 4, 1)), analysis.frame(wrapping("add", bounds.MAX, 1)))

    def test_the_sign_guard_stays_after_the_addition(self):
        _, body = bounds.frame(wrapping("add", 4, 1))
        self.assertLess(body.index("arithmetic 2 +"), body.index("compare 3 >="))

    def test_a_one_bit_wrap_is_not_validated_by_an_upper_bound(self):
        with self.assertRaisesRegex(ValueError, "wrapping index"):
            bounds.trial(wrapping("add", bounds.MAX, 1), True)

    def test_a_one_bit_underflow_is_not_validated_by_a_lower_bound(self):
        with self.assertRaisesRegex(ValueError, "wrapping index"):
            bounds.trial(wrapping("sub", bounds.MIN, 1), True)

    def test_safe_index_can_be_proved_after_both_guards(self):
        bounds.trial(wrapping("sub", -2, -9), True)

    def test_a_failed_guard_cannot_reach_the_index(self):
        bounds.trial(wrapping("add", -1, -1), True)

    def test_negative_offsets_remain_signed(self):
        _, body = bounds.frame(request(["bind 3 IntAdd r1 n-42"]))
        self.assertTrue(body.startswith("literal 65536 -42;arithmetic 3 + 1 65536;"))

    def test_cloned_histories_can_take_opposite_paths(self):
        trace = ["bind 1 IntLe r0 n1"]
        _, yes = bounds.frame(request([*trace, "guard r1 true"], "bound r0 n0"))
        _, no = bounds.frame(request([*trace, "guard r1 false"], "bound n0 r0"))
        self.assertEqual(yes.replace("guard 1 true", "guard 1 false"), no)

    def test_probe_cannot_collide_with_a_synthetic_temporary(self):
        with self.assertRaisesRegex(ValueError, "local outside"):
            bounds.frame(request([], "bound r65536 n0"))

    def test_duplicate_bindings_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "duplicate"):
            bounds.frame(request(["bind 1 literal n23", "bind 1 literal n42"]))

    def test_unknown_offset_cannot_become_a_non_strict_edge(self):
        with self.assertRaisesRegex(ValueError, "event"):
            bounds.frame(request(["edge r1 l0 -2"]))

    def test_only_the_real_tagged_range_is_translated(self):
        with self.assertRaisesRegex(Difference, "uniform integer limits"):
            bounds.frame(request([], "range r1 -65536 65536"))

    def test_an_out_of_range_literal_never_wraps_in_the_protocol(self):
        with self.assertRaisesRegex(ValueError, "invalid integer"):
            bounds.frame(request([], "index l0 n9223372036854775808"))

    def test_a_program_cannot_supply_bounds_operations(self):
        with self.assertRaisesRegex(ValueError, "bounds fixture origin"):
            bounds.frame(dict(request([]), library="sdk"))

    def test_the_compiler_library_owns_these_queries(self):
        with self.assertRaisesRegex(ValueError, "wrong bounds binary"):
            analysis.identify("fai-rc", request([]))


class Receipts(unittest.TestCase):
    def setUp(self):
        self.case = request(["bind 2 ArrayGet r0 r1"])
        read = ["eval", 2, 2, ["native", ["get", "int", "checked"]], [0, 1], None]
        length = ["eval", 65537, 65537, ["native", ["length"]], [0], None]
        self.blocks = [{"label": 0, "steps": [read, length], "exit": ["return", 0]},
                       {"label": -1, "steps": [], "exit": ["trap"]}]
        self.row = {"question": "index 1 65537", "limits": [[0, 1023], [1, 1024]], "bound": -1,
                    "answer": True, "graph": {"entry": {"blocks": self.blocks}}}

    def test_same_array_and_index_after_a_successful_read(self):
        self.assertTrue(bounds.project(self.case, self.row))

    def test_reading_a_different_array_does_not_supply_the_fact(self):
        self.blocks[0]["steps"][0][4][0] = 3
        with self.assertRaisesRegex(Difference, "ordered ANF"):
            bounds.project(self.case, self.row)

    def test_an_unchecked_read_cannot_establish_the_first_guard(self):
        self.blocks[0]["steps"][0][3][1][2] = "proven"
        with self.assertRaisesRegex(ValueError, "unknown array"):
            bounds.project(self.case, self.row)

    def test_weakening_the_difference_to_equality_changes_the_answer(self):
        self.row["bound"] = 0
        with self.assertRaisesRegex(Difference, "conclusion"):
            bounds.project(self.case, self.row)

    def test_the_lower_limit_is_independently_required(self):
        self.row["limits"][0][0] = -1
        with self.assertRaisesRegex(Difference, "conclusion"):
            bounds.project(self.case, self.row)

    def test_an_infeasible_interval_is_rejected(self):
        self.row["limits"][0][0] = 1024
        with self.assertRaisesRegex(ValueError, "proof interval"):
            bounds.project(self.case, self.row)

    def test_a_second_branch_cannot_skip_a_guard(self):
        branch = deepcopy(self.blocks[0])
        branch.update(steps=[], exit=["branch", 3, 2, -1])
        self.blocks.insert(0, branch)
        with self.assertRaisesRegex(ValueError, "bounds path"):
            bounds.project(self.case, self.row)
