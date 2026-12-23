"""Reconstruct the data-cell width on an exclusive edge into a rebuilding loop."""

from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_ownership as ownership


class InheritedWidthTests(unittest.TestCase):
    def setUp(self):
        self.read = ["eval", 3, 10, ["field", 1, 2], [1], None]
        self.first = {"label": 0, "inherited": [], "steps": [self.read], "exit": ["branch", 4, 1, 4]}
        self.middle = {"label": 1, "inherited": [1, 3], "steps": [], "exit": ["branch", 5, 2, 4]}
        self.last = {"label": 2, "inherited": [1, 3], "steps": [["reset", 1]],
                     "exit": ["link", [[6, 1]], [3]]}
        self.blocks = {0: self.first, 1: self.middle, 2: self.last}

    def width(self):
        return ownership.inherited_width(self.blocks, self.last, 1)

    def test_projection_in_a_dominating_branch_supplies_the_size(self):
        self.assertEqual(self.width(), 2)
        tokens = {}
        operations = list(ownership.steps(self.last, {1: "word"}, {1}, {}, tokens, self.blocks))
        self.assertEqual(operations, [{"reset": [1, ownership.RESET + 1]}])
        self.assertEqual(tokens, {ownership.RESET + 1: 2})

    def test_the_owner_must_be_live_across_every_intermediate_branch(self):
        self.middle["inherited"] = [3]
        with self.assertRaisesRegex(ValueError, "projected owner"):
            self.width()

    def test_an_unproven_join_cannot_reset_a_cell(self):
        self.first["exit"][-1] = 2
        with self.assertRaisesRegex(ValueError, "projected owner"):
            self.width()

    def test_both_sides_of_the_same_branch_are_still_a_join(self):
        self.middle["exit"][-1] = 2
        with self.assertRaisesRegex(ValueError, "projected owner"):
            self.width()

    def test_a_jump_is_not_an_inherited_branch_argument(self):
        self.middle["exit"] = ["jump", 2, [1]]
        with self.assertRaisesRegex(ValueError, "projected owner"):
            self.width()

    def test_a_projection_on_a_different_value_cannot_establish_the_width(self):
        self.read[4] = [3]
        with self.assertRaisesRegex(ValueError, "projected owner"):
            self.width()

    def test_width_conflicts_are_not_silently_resolved(self):
        self.first["steps"].append(["eval", 7, 11, ["field", 0, 3], [1], None])
        with self.assertRaisesRegex(ValueError, "inconsistent inherited"):
            self.width()

    def test_the_proof_walk_is_bounded_even_for_a_cycle(self):
        self.first["exit"] = ["trap"]
        self.last["exit"] = ["branch", 3, 1, 4]
        with self.assertRaisesRegex(ValueError, "projected owner"):
            self.width()
