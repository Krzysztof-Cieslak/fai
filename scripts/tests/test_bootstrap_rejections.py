"""A public refusal alone cannot prove a back-end error or trap."""

import hashlib
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cases as cases
import bootstrap_rebuild as rebuild
import bootstrap_rejections as recovery
from bootstrap_observations import Difference


def integer(pattern):
    source = ("module M\nlet invalid n = match n with | 18446744073709551617 -> 1 | _ -> 2\n"
              if pattern else "module M\nlet invalid = 18446744073709551617\n")
    error = {"kind": "Error", "ty": "Error"}
    params = [[0, ["bind", 0]]] if pattern else []
    body = {"kind": {"Let": {"value": {"kind": {"Local": 0}, "ty": "Int"},
                             "local": 2, "body": error}}, "ty": "Int"} if pattern else error
    nodes = ([[1, ["local", 0]], [3, ["constant", ["integer", 1]]], [5, ["constant", ["integer", 2]]],
              [6, ["match", 1, [[[2, ["invalidInteger"]], 3], [[4, ["any"]], 5]]]]]
             if pattern else [[0, ["invalidInteger"]]])
    case = {"name": "invalid", "files": [["M.fai", source]], "focus": "M.fai", "kind": "invalidCore",
            "library": "sdk", "expected": [{"params": [0] if pattern else [], "captures": [], "body": body}]}
    typed = {"id": ["M", "invalid"], "parameters": params, "nodes": nodes, "root": nodes[-1][0],
             "globals": [], "methods": [], "physical": "same",
             "source": {"signature": [len(params)], "types": [["apply", "Int", []]],
                        "terms": [[index, 0] for index, _ in nodes], "locals": []}}
    label = "pattern" if pattern else "expression"
    row = {"rejected": True, "subject": "invalid", "source": hashlib.sha256(source.encode()).hexdigest(),
           "typed": typed, "lowering": f"invalid integer {label} reached lowering"}
    return case, row


def measure(case, row):
    return recovery.compare(case, {"recovery": row,
                                   "driver": {"rejected": {recovery.key(case): rebuild.digest(row)}}})


class RejectedPrograms(unittest.TestCase):
    def test_expression_placeholder(self):
        self.assertEqual(measure(*integer(False)), {"invalidCore": 1})

    def test_pattern_placeholder(self):
        self.assertEqual(measure(*integer(True)), {"invalidCore": 1})

    def test_no_other_input_can_use_a_probe(self):
        case, row = integer(False)
        case["files"][0][1] += "// different\n"
        with self.assertRaisesRegex(Difference, "rejected source"):
            measure(case, row)

    def test_a_truncated_literal_is_not_an_error_node(self):
        case, row = integer(False)
        row["typed"]["nodes"][0][1] = ["constant", ["integer", 1]]
        with self.assertRaisesRegex(Difference, "expression placeholder"):
            measure(case, row)

    def test_a_wildcard_cannot_replace_a_bad_pattern(self):
        case, row = integer(True)
        row["typed"]["nodes"][-1][1][2][0][0][1] = ["any"]
        with self.assertRaisesRegex(Difference, "pattern placeholder"):
            measure(case, row)

    def test_unrelated_reference_failure_is_not_a_pattern_placeholder(self):
        case, row = integer(True)
        case["expected"][0]["body"]["kind"]["Let"]["body"] = {"kind": {"Lit": {"Int": 42}}}
        with self.assertRaisesRegex(Difference, "Rust pattern placeholder"):
            measure(case, row)

    def test_the_actual_lowering_error_has_to_be_observed(self):
        case, row = integer(True)
        row["lowering"] = "unresolved value"
        with self.assertRaisesRegex(Difference, "numeric lowering refusal"):
            measure(case, row)

    def test_rejected_program_must_not_emit_an_object(self):
        case, row = integer(True)
        row["batch"] = {}
        with self.assertRaisesRegex(ValueError, "numeric recovery"):
            measure(case, row)

    def test_rejected_fixture_must_be_unique(self):
        _, row = integer(True)
        with self.assertRaisesRegex(ValueError, "repeated"):
            recovery.index([row, row])

    def test_an_incomplete_run_is_not_evidence(self):
        with self.assertRaisesRegex(ValueError, "incomplete"):
            recovery.index([integer(False)[1], integer(True)[1]])

    def test_no_credit_for_rejection_without_lowering(self):
        case, _ = integer(False)
        self.assertEqual(cases.classify([{"kind": "rejection"}], [case]), "partial")

    def test_dropping_the_original_instruction_assertion_is_partial(self):
        case, _ = integer(True)
        self.assertEqual(cases.classify([{"kind": "rejection"}, {"kind": "instructions"}],
                                        [case, case]), "partial")
