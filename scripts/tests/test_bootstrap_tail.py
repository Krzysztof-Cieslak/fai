"""Sensitivity of the comparison between Rust destination passing and Fai loop back-edges."""

from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_tail as tail
import bootstrap_rebuild as rebuild
import bootstrap_differences as differences
from bootstrap_observations import Difference


def term(kind, **args):
    return {"kind": {kind: args}}


def var(slot):
    return {"kind": {"Local": slot}}


def bind(slot, value, body):
    return term("Let", local=slot, value=value, body=body)


def list_cell(head, token):
    return term("MakeData", tag=1, args=[var(head), {"kind": {"Lit": "Unit"}}],
                reuse=token, scalars=0, niche=None)


def guard(tag, matched, other):
    test = term("Prim", op="Eq", args=[term("DataTag", base=var(0), niche=None),
                                      {"kind": {"Lit": {"Int": tag}}}])
    return term("If", cond=test, then=matched, els=other)


def project(slot):
    return term("DataField", base=var(0), index={"Const": slot}, niche=None, scalar=False)


def reference():
    link = term("HoleFill", cell=var(6), field=1, hole=4)
    finish = term("Recur", args=[var(2), var(7)])
    make = bind(6, list_cell(1, 3), bind(7, link, finish))
    cons = bind(1, project(0), bind(2, project(1), term("Reset", value=var(0), token=3, body=make)))
    nil = term("MakeData", tag=0, args=[], reuse=None, scalars=0, niche=None)

    def close(value):
        return term("Drop", local=0, body=term("HoleClose", hole=4, base=value))

    body = guard(0, close(nil), guard(1, cons, close({"kind": "Error"})))
    return [{"params": [0], "captures": [],
             "body": term("HoleStart", hole=4, body=term("Join", params=[0, 4], body=body))}]


def evaluation(slot, op, arguments=(), token=None):
    return ["eval", slot, 0, op, list(arguments), token]


def block(index, steps, exit_, yes=(), no=(), inherited=()):
    return {"label": index, "params": [0] if index == 0 else [], "inherited": list(inherited),
            "exit": exit_, "steps": steps, "storage": [], "free": [[], []], "yes": list(yes), "no": list(no)}


def candidate():
    def condition(start, op):
        return [evaluation(start, ["tag", ["bit", 0]], [0]), evaluation(start + 1, ["literal", 0]),
                evaluation(start + 2, ["compare", op], [start, start + 1])]

    steps = [evaluation(8, ["field", 0, 2], [0]), evaluation(9, ["field", 1, 2], [0]), ["reset", 0],
             evaluation(10, ["immediate", 1]), evaluation(11, ["make", 1], [8, 10], 0)]
    blocks = [block(0, condition(1, "<>"), ["branch", 3, 1, 2], [0, 3], [3]),
              block(1, [evaluation(4, ["immediate", 1])], ["return", 4]),
              block(2, condition(5, "="), ["branch", 7, 3, 4], [7], [0, 7], [0]),
              block(3, steps, ["link", [[11, 1]], [9]], inherited=[0]), block(4, [], ["trap"])]
    entry = {"id": -1, "parameters": [0], "captures": [], "blocks": blocks, "loans": [], "peeks": [],
             "projections": [], "cursors": [], "closures": [],
             "signature": {"arguments": ["word"], "result": "word", "borrowed": [False], "reuse": None},
             "registers": [[i, "int" if i in (1, 2, 5, 6) else "word"] for i in range(12)]}
    return {"id": ["M", "copy"], "entry": entry, "calls": [], "lambdas": []}


class ListLoops(unittest.TestCase):
    def setUp(self):
        self.before, self.after = reference(), candidate()
        self.blocks = self.after["entry"]["blocks"]

    def compare(self):
        case = {"name": "copy", "expected": self.before}
        return tail.compare(case, {"owned": rebuild.digest(self.after), "batch": rebuild.digest({}),
                                   "comparison": {"definition": self.after, "batch": {}}})

    def test_control_paths_match_across_representations(self):
        self.assertEqual(self.compare(), {"tailGraph": 1})

    def test_header_must_include_the_original_destination(self):
        self.before[0]["body"]["kind"]["HoleStart"]["body"]["kind"]["Join"]["params"].pop()
        with self.assertRaisesRegex(Difference, "loop header"):
            self.compare()

    def test_reversed_list_condition(self):
        self.blocks[0]["steps"][2][3][1] = "="
        with self.assertRaisesRegex(Difference, "tail loop decisions"):
            self.compare()

    def test_trap_must_survive(self):
        self.blocks[4]["exit"] = ["return", 0]
        with self.assertRaisesRegex(Difference, "tail loop decisions"):
            self.compare()

    def test_changed_ownership_order(self):
        steps = self.blocks[3]["steps"]
        steps[0], steps[1] = steps[1], steps[0]
        with self.assertRaisesRegex(Difference, "tail loop decisions"):
            self.compare()

    def test_same_arity_does_not_cover_a_wrong_cursor(self):
        self.blocks[3]["exit"][-1] = [8]
        with self.assertRaisesRegex(Difference, "tail loop decisions"):
            self.compare()

    def test_must_use_the_empty_slot_for_the_link(self):
        self.blocks[3]["exit"][1][0][1] = 0
        with self.assertRaisesRegex(ValueError, "recursive field"):
            self.compare()

    def test_extra_action_cannot_be_discarded(self):
        self.blocks[3]["steps"].insert(2, ["dup", 8])
        with self.assertRaisesRegex(Difference, "tail loop decisions"):
            self.compare()

    def test_the_same_reuse_token_cannot_claim_a_second_link(self):
        self.blocks[3]["steps"].append(evaluation(12, ["make", 1], [8, 10], 0))
        self.after["entry"]["registers"].append([12, "word"])
        self.blocks[3]["exit"][1].append([12, 1])
        with self.assertRaisesRegex(ValueError, "reuse token"):
            self.compare()

    def test_recycling_the_second_cell_is_observable_in_output_order(self):
        first, second = ("cell", 9, "x"), ("cell", 8, "x")
        target = ("input", 0)
        edges = ("next", [(first, 1), (second, 1)], [2])
        tree = (("case", target, 0), (), ([], (("case", target, 1), ([], edges), ())))
        self.assertEqual(tail.placements(tree, [(target, 8)]), [(target, 1)])
        self.assertEqual(tail.placements(tree, [(target, 9)]), [(target, 0)])

    def test_an_equal_graph_cannot_explain_a_different_reuse_decision(self):
        with self.assertRaisesRegex(Difference, "Fai reuses the inner cell"):
            differences.alternative("inner-list-reuse", self.after, {"functions": [{"blocks": []}]},
                                    {"expected": self.before})
