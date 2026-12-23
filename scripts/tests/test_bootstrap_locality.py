"""Check graph translation, site identity and the separation of local and program facts."""

from copy import deepcopy
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_analysis as analysis
import bootstrap_locality as locality
from bootstrap_observations import Difference


def node(op, data, ty="Error"):
    return {"kind": {op: data}, "ty": ty}


UNIT = node("Lit", "Unit", "Unit")


def local(slot):
    return node("Local", slot)


def cell(*inputs):
    return node("MakeData", {"tag": 0, "args": list(inputs), "reuse": None, "scalars": 0, "niche": None})


def bind(slot, value, body):
    return node("Let", {"local": slot, "value": value, "body": body})


def entry(body, params=()):
    return {"params": list(params), "captures": [], "body": body}


def dup(slot):
    return node("Dup", {"local": slot, "body": UNIT})


def fixture(body, kind="localAcquisitions"):
    program = kind.startswith("program")
    graph = [{"id": {"name": "entry", "module": "M"}, "fns": [entry(body)], "reuse_entry": None, "reuse_sig": []}]
    return {"kind": kind, "name": "entry", "library": "ownership", "query": True,
            "test": ("locality::program::" if program else "locality::") + "tests::fixture",
            "origin": "crates/fai-rc/src/locality/" + ("program/" if program else "") + "tests.rs",
            "focus": "definitions.json", "files": [["definitions.json", json.dumps(graph)]],
            "expected": ["ProvenRoot"]}


class TranslateTests(unittest.TestCase):
    def test_aliases_use_the_same_root(self):
        case = fixture(bind(2, cell(UNIT), bind(3, local(2), dup(3))))
        self.assertEqual(locality.frames(case), "entry#-1 - - -;0 - -|return 0|immediate 0 1|make 1 0 0 -|dup 1")

    def test_aliases_do_not_move_publication_after_the_tested_use(self):
        send = node("Foreign", {"symbol": "fai_send", "marshalled": False, "args": [local(2)]})
        case = fixture(bind(1, cell(UNIT), bind(2, local(1), bind(3, send, dup(1)))))
        self.assertTrue(locality.frames(case).endswith("|publish 2 1|dup 1"))

    def test_reconstruction_names_the_old_owner(self):
        rebuilt = cell(UNIT)
        rebuilt["kind"]["MakeData"]["reuse"] = 7
        reset = node("Reset", {"token": 7, "value": local(2), "body": rebuilt})
        self.assertTrue(locality.frames(fixture(bind(2, cell(UNIT), reset))).endswith("|reset 1|make 2 0 0 1"))

    def test_two_returns_share_one_continuation(self):
        branch = node("If", {"cond": local(3), "then": cell(UNIT), "els": local(3)})
        result = locality.Blocks(entry(bind(5, branch, dup(5)), [3])).frame(-1)
        self.assertEqual(result, "-1 - 3 -;0 3 -|branch 3 1 2;1 - 3|jump 3 5|immediate 4 1|make 5 0 4 -;"
                                 "2 - 3|jump 3 3;3 6 3|return 7|dup 6|immediate 7 1")

    def test_nonreturning_path_never_flows_into_the_join(self):
        branch = node("If", {"cond": local(0), "then": {"kind": "Error"}, "els": local(0)})
        code = locality.Blocks(entry(branch, [0])).frame(-1)
        self.assertIn(";1 - 0|trap;2 - 0|jump 3 0;", code)

    def test_captures_are_explicit_and_ordered(self):
        closure = node("MakeClosure", {"func": 2, "captures": [3, 1], "alloc": "Heap"})
        code = locality.Blocks(entry(closure, [1, 3])).frame(-1)
        self.assertTrue(code.endswith("|closure 4 2 3,1"))

    def test_scalar_projection_keeps_its_physical_type(self):
        field = node("DataField", {"base": local(8), "index": {"Const": 0}, "niche": None,
                                   "scalar": True}, "Float")
        self.assertEqual(locality.frames(fixture(bind(8, cell(UNIT), field))),
                         "entry#-1 - - 2;0 - -|return 2|immediate 0 1|make 1 0 0 -|field 2 1 0 1")

    def test_unrecognized_primitive_never_becomes_a_reader(self):
        with self.assertRaisesRegex(ValueError, "primitive"):
            locality.frames(fixture(node("Prim", {"op": "Unknown", "args": [UNIT]})))

    def test_unrecognized_native_calls_do_not_reach_an_emitter(self):
        bad = node("Foreign", {"symbol": "unrecognized", "marshalled": False, "args": [UNIT]})
        with self.assertRaisesRegex(ValueError, "publication boundary"):
            locality.frames(fixture(bad))

    def test_ordinary_source_cannot_supply_an_ownership_graph(self):
        with self.assertRaisesRegex(ValueError, "origin"):
            locality.frames(dict(fixture(UNIT), library="sdk"))

    def test_a_program_query_cannot_be_sent_to_the_local_fixture(self):
        with self.assertRaisesRegex(ValueError, "origin"):
            locality.frames(dict(fixture(UNIT), kind="programAcquisitions"))

    def test_loops_with_a_different_parameter_list_are_refused(self):
        with self.assertRaisesRegex(Difference, "loop parameters"):
            locality.frames(fixture(node("Join", {"params": [0], "body": UNIT})))

    def test_case_titles_never_supply_fixture_input(self):
        first = fixture(UNIT)
        self.assertEqual(locality.frames(first), locality.frames(dict(first, test=first["test"] + "2", expected=None)))


class ProjectionTests(unittest.TestCase):
    def setUp(self):
        self.case = fixture(bind(0, cell(UNIT), dup(0)))
        self.block = {"label": 0, "params": [], "inherited": [], "yes": [], "no": [], "storage": [],
                      "free": [[], []], "exit": ["return", 0],
                      "steps": [["eval", 0, 0, ["immediate", 1], [], None],
                                ["eval", 1, 1, ["make", 0], [0], None], ["dup", 1]]}
        fn = {"id": -1, "captures": [], "parameters": [], "registers": [], "closures": [], "blocks": [self.block]}
        definition = {"id": ["M", "entry"], "entry": fn, "lambdas": []}
        record = {"key": ["M.entry", -1], "work": 6, "arity": 0, "captures": 0, "limited": False,
                  "sites": [[0, 1, 1, "allocate", "local"], [0, 2, 1, "acquire", "local"]]}
        self.driver = {"sources": "a" * 64, "compiler": "b" * 64, "program": "c" * 64}
        self.row = {"local": [record], "program": [deepcopy(record)], "definitions": [definition],
                    "rounds": 2, "converged": True, "driver": self.driver}
        self.evidence = {"answer": ["ProvenRoot"], "trace": self.row}

    def test_matching_acquisitions(self):
        self.assertEqual(analysis.verify(self.case, self.evidence), {"localAcquisitions": 1})

    def test_a_program_reason_cannot_mask_a_local_difference(self):
        self.row["local"][0]["sites"][1][4] = "published"
        with self.assertRaisesRegex(Difference, "measured analysis"):
            analysis.verify(self.case, self.evidence)

    def test_changed_parameter_origin_is_observed(self):
        self.row["program"][0]["result"] = {"reason": None, "roots": [["parameter", 1, [0, 2]]]}
        case = fixture(bind(0, cell(UNIT), dup(0)), "programResult")
        self.assertEqual(locality.project(case, self.row), ["field", 1, [0, 2]])

    def test_a_missing_dup_cannot_be_hidden_by_the_saved_answer(self):
        self.block["steps"].pop()
        with self.assertRaisesRegex(Difference, "round-trip"):
            analysis.verify(self.case, self.evidence)

    def test_missing_site_is_rejected(self):
        self.row["program"][0]["sites"].pop()
        with self.assertRaisesRegex(Difference, "classification sites"):
            analysis.verify(self.case, self.evidence)

    def test_a_raw_field_cannot_be_added_to_a_word_only_input(self):
        self.row["definitions"][0]["entry"]["registers"] = [[1, "float"]]
        with self.assertRaisesRegex(Difference, "round-trip"):
            analysis.verify(self.case, self.evidence)

    def test_work_limit_must_revoke_proofs(self):
        self.row["local"][0]["limited"] = True
        with self.assertRaisesRegex(ValueError, "outcomes"):
            analysis.verify(self.case, self.evidence)

    def test_trial_count_is_part_of_the_property_receipt(self):
        group = {"test::proptests::example": {"queryAssertions": True,
                 "observations": [{"kind": self.case["kind"], "evidence": self.evidence}]}}
        with self.assertRaisesRegex(Difference, "complete analysis property"):
            analysis.receipt({"fai-rc": group}, self.driver["compiler"], self.driver["sources"])

    def test_driver_must_be_built_by_the_measured_compiler(self):
        group = {"example": {"queryAssertions": True,
                 "observations": [{"kind": self.case["kind"], "evidence": self.evidence}]}}
        with self.assertRaisesRegex(Difference, "driver identity"):
            analysis.receipt({"fai-rc": group}, "x" * 64, self.driver["sources"])
