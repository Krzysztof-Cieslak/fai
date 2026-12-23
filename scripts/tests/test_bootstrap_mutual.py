"""Independent checks of the machine blocks on both sides of a recursive transfer."""

from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_mutual as mutual
from bootstrap_observations import Difference


def signature(name, count):
    return {"name": name, "params": ["i64"] * count, "returns": ["i64"]}


def member(own, other, args):
    block = {"params": own["params"], "ops": [{"call": [other["name"], args]}],
             "exit": {"return": [len(own["params"])]}}
    fn = {"signature": own, "blocks": [block], "export": True, "slots": [8]}
    return {"batch": "original", "typed": "source", "owned": "body",
            "code": {"functions": [fn, {"signature": "bridge"}], "imports": [other], "data": []}}


class MutualTransfers(unittest.TestCase):
    def setUp(self):
        left, right = signature("a", 1), signature("b", 2)
        self.initial = {"M.a": member(left, right, [0, 0]), "M.b": member(right, left, [1])}
        self.loops = deepcopy(self.initial)
        for name, place in [("M.a", 1), ("M.b", 2)]:
            fn = mutual.entry(self.loops[name])
            params = fn["signature"]["params"]
            fn["blocks"] = [
                {"params": params, "ops": [], "exit": {"jump": [place, list(range(len(params)))]}},
                {"params": ["i64"], "ops": [], "exit": {"jump": [2, [0, 0]]}},
                {"params": ["i64", "i64"], "ops": [], "exit": {"jump": [1, [1]]}},
            ]
            fn["slots"] = []
            self.loops[name]["batch"] = "combined"

    def test_member_parameters_keep_their_original_width(self):
        self.assertEqual(mutual.compare(self.initial, self.loops), [["a", "b"]])

    def test_an_ordinary_call_is_not_a_combined_entry(self):
        self.assertEqual(mutual.compare(self.initial, self.initial), [])

    def test_the_other_entry_cannot_receive_this_members_arguments(self):
        mutual.entry(self.loops["M.a"])["blocks"][0]["exit"]["jump"][0] = 2
        with self.assertRaisesRegex(Difference, "combined entry"):
            mutual.compare(self.initial, self.loops)

    def test_both_copies_cannot_launder_a_swapped_argument(self):
        for row in self.loops.values():
            mutual.entry(row)["blocks"][2]["exit"]["jump"][1] = [0]
        with self.assertRaisesRegex(Difference, "combined entry"):
            mutual.compare(self.initial, self.loops)

    def test_a_change_to_a_wrapper_is_observable(self):
        self.loops["M.a"]["code"]["functions"][1]["signature"] = "different"
        with self.assertRaisesRegex(Difference, "first-class wrappers"):
            mutual.compare(self.initial, self.loops)

    def test_member_ownership_must_be_checked_before_rewriting(self):
        self.loops["M.a"]["owned"] = "other"
        with self.assertRaisesRegex(Difference, "pre-transfer"):
            mutual.compare(self.initial, self.loops)

    def test_a_call_result_cannot_be_discarded_at_the_jump(self):
        mutual.entry(self.initial["M.a"])["blocks"][0]["exit"]["return"] = [0]
        with self.assertRaisesRegex(Difference, "tail result"):
            mutual.compare(self.initial, self.loops)

    def test_a_missing_argument_is_not_padding(self):
        mutual.entry(self.initial["M.a"])["blocks"][0]["ops"][0]["call"][1] = [0]
        with self.assertRaisesRegex(Difference, "member arguments"):
            mutual.compare(self.initial, self.loops)

    def test_independent_self_edges_do_not_form_a_group(self):
        row = self.initial["M.a"]
        row["code"]["imports"] = [signature("a", 1)]
        mutual.entry(row)["blocks"][0]["ops"][0]["call"] = ["a", [0]]
        with self.assertRaisesRegex(Difference, "strongly connected"):
            mutual.compare(self.initial, self.loops)

    def test_a_private_literal_needed_by_a_sibling_must_be_copied(self):
        self.initial["M.a"]["code"]["data"] = [{"name": "text_x", "writable": False, "export": False}]
        with self.assertRaisesRegex(Difference, "literal graph"):
            mutual.compare(self.initial, self.loops)

    def test_both_destinations_are_rebased_without_changing_operands(self):
        self.assertEqual(mutual.shifted({"branch": [0, [1, [3]], [2, [4, 5]]]}, 5),
                         {"branch": [0, [6, [3]], [7, [4, 5]]]})
