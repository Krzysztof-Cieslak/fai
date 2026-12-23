"""Independent checks for the inputs and results of private solver operations."""

import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_analysis as analysis
from bootstrap_observations import Difference
import bootstrap_shapes as shapes
import bootstrap_solver as solver


def query(name, items):
    kind, operation, _ = solver.TYPES[name]
    source = "evidence" if name.startswith("evidence::") else "prop_tests"
    return {"kind": kind, "test": name, "name": operation, "query": True,
            "origin": f"crates/fai-types/src/{source}.rs", "library": "type",
            "focus": "type.json", "files": [["type.json", json.dumps(items)]]}


def trace(case, result):
    tokens = shapes.tokens(case)
    ty = solver.record(tokens) if case["kind"] == "recordScheme" else shapes.tree(tokens)
    return {"tokens": tokens, "operation": case["name"], "type": ty, "result": result}


class EquationTests(unittest.TestCase):
    def setUp(self):
        self.case = query("prop_tests::unify_makes_sides_equal",
                          ["var:0", "var:1", "tuple:2", "Int", "var:0", "tuple:2", "tuple:2"])
        self.answer = shapes.tree(["Int", "Int", "tuple:2"])

    def test_both_operands_share_one_variable_pool(self):
        analysis.identify("fai-types", self.case)
        row = trace(self.case, [self.answer, self.answer])
        self.assertEqual(analysis.project(self.case, row), [["Int", "Int", "tuple:2"]] * 2)

    def test_cannot_freshen_operands_independently(self):
        wrong = shapes.tree(["Int", "var:0", "tuple:2"])
        with self.assertRaisesRegex(Difference, "unifier"):
            analysis.project(self.case, trace(self.case, [wrong, wrong]))

    def test_distinct_unconstrained_variables_remain_distinct(self):
        pair = shapes.tree(["var:2", "var:3", "tuple:2"])
        expected = shapes.tree(["var:0", "var:1", "tuple:2"])
        self.assertEqual(solver.equation([pair, pair]), [expected, expected])

    def test_cyclic_equation_through_a_chain(self):
        left = shapes.tree(["var:0", "var:1", "tuple:2"])
        right = shapes.tree(["var:1", "List", "var:0", "apply", "tuple:2"])
        self.assertIsNone(solver.equation([left, right]))

    def test_arrow_and_product_do_not_unify(self):
        left = shapes.tree(["Int", "Unit", "tuple:2"])
        right = shapes.tree(["Int", "Unit", "arrow"])
        self.assertIsNone(solver.equation([left, right]))

    def test_fresh_variable_does_not_capture_any_input_variable(self):
        item = query("prop_tests::fresh_var_unifies_with_anything", ["List", "var:3", "apply"])
        output = shapes.tree(["List", "var:0", "apply"])
        self.assertEqual(analysis.project(item, trace(item, [output, output]))[0], ["List", "var:0", "apply"])

    def test_changed_input(self):
        row = trace(self.case, [self.answer, self.answer])
        row["type"] = self.answer
        with self.assertRaisesRegex(Difference, "solver input"):
            analysis.project(self.case, row)

    def test_wrong_crate(self):
        with self.assertRaisesRegex(ValueError, "solver operation"):
            analysis.identify("fai-core", self.case)

    def test_wrong_property(self):
        self.case["test"] = "prop_tests::reify_is_stable"
        with self.assertRaisesRegex(ValueError, "solver operation"):
            analysis.identify("fai-types", self.case)

    def test_no_expected_answer_in_request(self):
        self.case["expected"] = "keep the reference result private"
        self.assertEqual(analysis.frame(self.case),
                         "solver\tpair\tvar:0 var:1 tuple:2 Int var:0 tuple:2 tuple:2")

    def test_reified_structure(self):
        tokens = ["List", "Int", "Unit", "arrow", "apply", "var:0", "tuple:2"]
        self.assertEqual(solver.tokens(shapes.tree(tokens)), tokens)

    def test_reification_cannot_drop_a_variable(self):
        item = query("prop_tests::reify_is_stable", ["var:3", "var:1", "arrow"])
        row = trace(item, [shapes.tree(["var:0", "var:0", "arrow"])])
        with self.assertRaisesRegex(Difference, "sharing"):
            analysis.project(item, row)

    def test_empty_rendering(self):
        item = query("prop_tests::render_is_stable", ["Unit"])
        with self.assertRaisesRegex(ValueError, "missing rendered"):
            analysis.project(item, trace(item, ""))

    def test_incomplete_repeat(self):
        with self.assertRaisesRegex(Difference, "complete property"):
            solver.trials("prop_tests::render_is_stable", [{}] * 256)

    def test_symmetric_query_needs_both_directions(self):
        item = {"evidence": {"trace": trace(self.case, [self.answer, self.answer])}}
        with self.assertRaisesRegex(Difference, "reverse equation"):
            solver.trials("prop_tests::unify_is_symmetric", [item] * 512)


class RowTests(unittest.TestCase):
    def test_variable_numbers_follow_sorted_labels(self):
        case = query("prop_tests::record_reification_preserves_sharing_under_field_permutation",
                     ["var:2", "var:3", "var:2", "closed:item2,item0,item1"])
        terms = ["var:0", "var:1", "var:1", "closed:item0,item1,item2"]
        row = trace(case, [shapes.tree(terms)])
        self.assertEqual(analysis.project(case, row), [[0, 1], terms])

    def test_duplicate_input_label(self):
        with self.assertRaisesRegex(ValueError, "permutation"):
            solver.record(["var:0", "var:1", "closed:item0,item0"])

    def test_offsets_follow_first_appearance_and_preserve_row_identity(self):
        case = query("evidence::proptests::requirements_are_complete_deduped_and_ordered",
                     ["Int", "open:2:b", "Int", "open:1:b", "Int", "Int", "open:2:a,b", "Unit",
                      "arrow", "arrow", "arrow"])
        wanted = [[2, "a"], [2, "b"], [1, "b"]]
        self.assertEqual(analysis.project(case, trace(case, wanted)), wanted)

    def test_no_duplicate_offset(self):
        case = query("evidence::proptests::requirements_are_complete_deduped_and_ordered",
                     ["Int", "open:2:b", "Int", "open:2:b", "Unit", "arrow", "arrow"])
        with self.assertRaisesRegex(Difference, "row and label order"):
            analysis.project(case, trace(case, [[2, "b"], [2, "b"]]))


def literal(name, raw):
    test = "proptests::" + name
    return {"kind": solver.LITERALS[test][0], "test": test, "name": "", "query": True,
            "origin": "crates/fai-core/src/proptests.rs", "library": "literal", "focus": "lexeme",
            "files": [["lexeme", raw]]}


class LiteralTests(unittest.TestCase):
    def test_unsigned_upper_half(self):
        item = literal("hex_literals_round_trip", "0XFFFFFFFFFFFFFFFF")
        self.assertEqual(analysis.project(item, {"raw": item["files"][0][1], "integer": -1}), -1)

    def test_minimum_integer(self):
        raw = "-9223372036854775808"
        item = literal("decimal_literals_round_trip", raw)
        self.assertEqual(analysis.project(item, {"raw": raw, "integer": int(raw)}), -(1 << 63))

    def test_trailing_separator(self):
        item = literal("underscores_are_ignored", "1_2_")
        self.assertEqual(analysis.project(item, {"raw": "1_2_", "integer": 12}), 12)

    def test_escaped_bytes(self):
        raw = '"λ\\0\\\\\\"\\r\\n\\t"'
        item = literal("string_literals_round_trip", raw)
        decoded = 'λ\0\\"\r\n\t'
        self.assertEqual(analysis.project(item, {"raw": raw, "decoded": decoded}), list(decoded.encode()))

    def test_malformed_lexemes_only_require_an_outcome(self):
        item = literal("string_decoding_never_panics", "\0\tλ\n")
        analysis.identify("fai-core", item)
        self.assertEqual(analysis.frame(item), "literal\tstring\t0,9,206,187,10")
        self.assertTrue(analysis.project(item, {"raw": "\0\tλ\n", "error": "invalid literal"}))

    def test_empty_lexeme_has_an_explicit_frame(self):
        item = literal("string_decoding_never_panics", "")
        self.assertEqual(analysis.frame(item), "literal\tstring\t-")

    def test_termination_requires_a_decoded_value_or_error(self):
        item = literal("string_decoding_never_panics", "")
        with self.assertRaisesRegex(ValueError, "decoder result"):
            analysis.project(item, {"raw": ""})

    def test_a_valid_escaped_string_has_to_decode(self):
        item = literal("string_literals_round_trip", '"a"')
        with self.assertRaisesRegex(ValueError, "failed to decode"):
            analysis.project(item, {"raw": '"a"', "error": "invalid literal"})
