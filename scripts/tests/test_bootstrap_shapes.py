"""Field classification depends on representation, order and distinct work limits."""

import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_shapes as shapes
from bootstrap_observations import Difference


def fixture(tokens, kind, cap=2):
    return {"kind": kind, "name": str(cap), "files": [["type.json", json.dumps(tokens)]]}


def measured(ty, release=None, comparison=None, storage="other", budget=2):
    return {"type": ty, "release": release, "comparison": comparison, "storage": storage, "budget": budget}


class LayoutInputs(unittest.TestCase):
    def test_arrow_operands_and_result_retain_their_order(self):
        self.assertEqual(shapes.tree(["Int", "Bool", "arrow"]),
                         ["apply", "->", [["apply", "Int", []], ["apply", "!", []], ["apply", "Bool", []]]])

    def test_a_closed_empty_record_has_no_unbound_tail(self):
        self.assertEqual(shapes.tree(["closed:"]), ["apply", "#=", []])

    def test_an_open_record_retains_its_row(self):
        self.assertEqual(shapes.tree(["String", "open:3:x"]),
                         ["apply", "#+x", [["apply", "String", []], ["parameter", 3]]])

    def test_a_type_variable_can_be_repeated(self):
        self.assertEqual(shapes.tree(["var:0", "var:0", "tuple:2"]),
                         ["apply", "*", [["parameter", 0], ["parameter", 0]]])

    def test_a_tuple_cannot_consume_a_nonexistent_slot(self):
        with self.assertRaisesRegex(ValueError, "operands"):
            shapes.tree(["Bool", "tuple:2"])

    def test_record_labels_must_match_physical_layout_order(self):
        with self.assertRaisesRegex(ValueError, "layout order"):
            shapes.tree(["Int", "String", "closed:z,a"])

    def test_unused_type_operands_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "extra type"):
            shapes.tree(["Int", "Bool"])

    def test_whitespace_cannot_add_a_second_instruction(self):
        with self.assertRaisesRegex(ValueError, "tokens"):
            shapes.tokens(fixture(["Int\tBool"], "releaseFields"))


class ClassificationChecks(unittest.TestCase):
    def test_integer_counts_as_an_owner_on_release(self):
        tokens = ["Int", "Bool", "tuple:2"]
        fields = ["int", "immediate"]
        row = measured(shapes.tree(tokens), fields, fields)
        self.assertEqual(shapes.project(fixture(tokens, "releaseFields"), row), ["Boxed", "Immediate"])
        self.assertEqual(shapes.project(fixture(tokens, "comparisonFields"), row), ["Int", "Immediate"])

    def test_empty_comparison_is_not_an_inline_comparison(self):
        tokens = ["closed:"]
        row = measured(shapes.tree(tokens), comparison=[])
        with self.assertRaisesRegex(Difference, "comparison classes"):
            shapes.project(fixture(tokens, "comparisonFields"), row)

    def test_an_immediate_field_counts_against_the_comparison_budget_only(self):
        tokens = ["Bool", "Int", "String", "tuple:3"]
        row = measured(shapes.tree(tokens), ["immediate", "int", "uniform"])
        self.assertEqual(shapes.project(fixture(tokens, "releaseFields"), row), ["Immediate", "Boxed", "Boxed"])
        self.assertIsNone(shapes.project(fixture(tokens, "comparisonFields"), row))

    def test_an_unknown_slot_cannot_be_reported_as_uniform(self):
        tokens = ["error", "Int", "tuple:2"]
        row = measured(shapes.tree(tokens), ["uniform", "int"])
        with self.assertRaisesRegex(Difference, "release classes"):
            shapes.project(fixture(tokens, "releaseFields"), row)

    def test_the_ninth_generic_field_requires_a_scalar_bit(self):
        tokens = ["var:0"] * 9 + ["tuple:9"]
        row = measured(shapes.tree(tokens), ["dynamic"] * 9, budget=9)
        self.assertEqual(shapes.project(fixture(tokens, "structuralShape", 9), row)["scalars"], 511)

    def test_inner_leaf_arrays_are_children_of_the_outer_array(self):
        tokens = ["Array", "Array", "Bool", "apply", "apply"]
        row = measured(shapes.tree(tokens), storage="boxed")
        self.assertEqual(shapes.project(fixture(tokens, "arrayRelease"), row), [False, False])

    def test_integer_arrays_must_retain_their_child_scan(self):
        tokens = ["Array", "Int", "apply"]
        row = measured(shapes.tree(tokens), storage="leaf")
        with self.assertRaisesRegex(Difference, "array child scan"):
            shapes.project(fixture(tokens, "arrayRelease"), row)

    def test_the_wire_class_cannot_replace_the_original_type(self):
        tokens = ["Array", "Float", "apply"]
        row = measured(shapes.tree(["Array", "error", "apply"]), storage="boxed")
        with self.assertRaisesRegex(Difference, "unprojected input"):
            shapes.project(fixture(tokens, "arrayRelease"), row)
