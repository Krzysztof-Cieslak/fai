"""Exercise the independent branch solver and the strict comparison of compiler replies."""

from collections import Counter
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_equations as equations


def arrow(arg, result):
    return ["apply", "->", [arg, ["apply", "!", []], result]]


class Equations(unittest.TestCase):
    def test_both_branches_share_the_enclosing_arguments(self):
        a, b = ["parameter", 0], ["parameter", 1]
        self.assertEqual(equations.solve(0, 1), arrow(a, arrow(a, arrow(b, a))))

    def test_repeated_variable_requires_the_same_solution(self):
        self.assertEqual(equations.solve(("*", 0, 0), ("*", ("Bool",), ("Char",))), "FAI3001")

    def test_occurs_check_follows_an_alias(self):
        self.assertEqual(equations.solve(("*", 0, 1), ("*", 1, ("List", 0))), "FAI3002")

    def test_a_nested_record_cycle_precedes_a_later_disagreement(self):
        first = (equations.RECORD, ("Bool",), 0)
        second = (equations.RECORD, 0, ("List", 0))
        self.assertEqual(equations.solve(first, second), "FAI3002")

    def test_type_variables_in_result_follow_parameter_numbering(self):
        a = ["parameter", 0]
        b = ["parameter", 1]
        c = ["parameter", 2]
        term = ("List", ("*", 2, 0))
        result = ["apply", "List", [["apply", "*", [c, a]]]]
        self.assertEqual(equations.solve(term, term), arrow(a, arrow(b, arrow(c, result))))

    def test_each_equation_occurs_once_and_identifies_the_complete_right_operand(self):
        pairs = set()
        totals = Counter()
        shapes = list(equations.terms())
        for left, (source, cases) in zip(shapes, equations.batches(), strict=True):
            for right, (solution, (start, end)) in zip(shapes, cases.values(), strict=True):
                lhs, rhs = equations.expression(left), equations.expression(right)
                self.assertEqual(source[start:end].decode(), rhs)
                self.assertTrue(source[:start].endswith(f"then {lhs} else ".encode()))
                pairs.add((lhs, rhs))
                totals[solution if isinstance(solution, str) else "principal"] += 1
        self.assertEqual(len(pairs), 2304)
        self.assertEqual(totals, {"principal": 400, "FAI3001": 1768, "FAI3002": 136})


class Comparison(unittest.TestCase):
    def setUp(self):
        self.path = Path("source/Equations.fai")
        a, b = ["parameter", 0], ["parameter", 1]
        self.solution = arrow(a, arrow(a, arrow(b, a)))
        self.cases = {"a": (self.solution, [40, 41]), "b": ("FAI3001", [78, 81]), "c": ("FAI3002", [108, 111])}
        self.symbols = {"schemaVersion": 1, "truncated": False, "symbols": [
            {"name": name, "path": "Equations." + name, "signature": "'a -> 'a -> 'b -> 'a"}
            for name in self.cases
        ]}
        self.rust = {"schemaVersion": 1, "ok": False, "diagnostics": []}
        self.fai = {"schemaVersion": 1, "module": "Equations", "ok": False, "warnings": [], "diagnostics": [], "bindings": {
            "Equations.a": {"type": "'a -> 'a -> 'b -> 'a", "value": self.solution}
        }}
        for code, (start, end) in list(self.cases.values())[1:]:
            self.rust["diagnostics"].append({"code": code, "severity": "error", "message": "bad branch",
                                            "primary": {"file": self.path.name, "byteStart": start, "byteEnd": end}})
            self.fai["diagnostics"].append({"code": code, "path": str(self.path), "span": [start, end],
                                           "message": "bad branch"})

    def compare(self):
        return equations.compare(self.path, self.cases, self.rust, self.symbols, self.fai)

    def test_valid_siblings_survive_rejected_equations(self):
        self.assertEqual(self.compare(), {"a": ["'a -> 'a -> 'b -> 'a", self.solution],
                                          "b": ["FAI3001", [78, 81], "bad branch"],
                                          "c": ["FAI3002", [108, 111], "bad branch"]})

    def test_shared_variable_lost_despite_identical_display(self):
        self.fai["bindings"]["Equations.a"]["value"] = arrow(["parameter", 2], self.solution[2][2])
        with self.assertRaisesRegex(ValueError, "structure"):
            self.compare()

    def test_both_compilers_fail_to_report_the_cycle(self):
        self.rust["diagnostics"].pop()
        self.fai["diagnostics"].pop()
        with self.assertRaisesRegex(ValueError, "missing"):
            self.compare()

    def test_both_compilers_report_a_different_error_kind(self):
        self.fai["diagnostics"][1]["code"] = self.rust["diagnostics"][1]["code"] = "FAI3001"
        with self.assertRaisesRegex(ValueError, "FAI3002"):
            self.compare()

    def test_both_compilers_move_the_same_error_to_another_operand(self):
        self.rust["diagnostics"][0]["primary"]["byteStart"] = 79
        self.fai["diagnostics"][0]["span"][0] = 79
        with self.assertRaisesRegex(ValueError, "expected"):
            self.compare()

    def test_error_order(self):
        self.fai["diagnostics"].reverse()
        with self.assertRaisesRegex(ValueError, "expected"):
            self.compare()

    def test_provisional_type_in_the_checked_binding_table(self):
        self.fai["bindings"]["Equations.b"] = self.fai["bindings"]["Equations.a"]
        with self.assertRaisesRegex(ValueError, "rejected branch"):
            self.compare()

    def test_earlier_declaration_in_checked_bindings(self):
        self.fai["bindings"]["Equations.removed"] = self.fai["bindings"]["Equations.a"]
        with self.assertRaisesRegex(ValueError, "checked definition"):
            self.compare()

    def test_candidate_withdraws_an_accepted_binding(self):
        self.fai["bindings"].clear()
        with self.assertRaisesRegex(ValueError, "missing binding"):
            self.compare()

    def test_unexpected_warning(self):
        self.fai["warnings"].append({"code": "FAI2010"})
        with self.assertRaisesRegex(ValueError, "replies"):
            self.compare()

    def test_incomplete_reference_symbols(self):
        self.symbols["symbols"].pop()
        with self.assertRaisesRegex(ValueError, "branch definition"):
            self.compare()

    def test_duplicate_reference_entry(self):
        self.symbols["symbols"].append(self.symbols["symbols"][0])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.compare()

    def test_lost_component_solution_in_diagnostic(self):
        self.fai["diagnostics"][0]["message"] = "other types"
        with self.assertRaisesRegex(ValueError, "expected"):
            self.compare()
