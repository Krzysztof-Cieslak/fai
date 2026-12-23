"""The differential runner must reject missing and weakened observations."""

from copy import deepcopy
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cases as cases
import bootstrap_expression as expression
import bootstrap_observations as obs
import bootstrap_ownership as ownership
import bootstrap_qualification as qualification
import bootstrap_rebuild as rebuild


def program(kind, name, expected):
    return {"origin": "crates/fai-types/src/tests.rs", "test": "tests::swap", "library": "sdk",
            "files": [["Main.fai", "module M\n// π\nlet swap x y = (y, x)\n"]],
            "focus": "Main.fai", "kind": kind, "name": name, "expected": expected}


class FormatterReplay(unittest.TestCase):
    def setUp(self):
        self.text = 'module M\n\nlet value = "λ"\n'
        self.case = {**program("format", "", self.text), "files": [["Main.fai", self.text]], "query": True}
        self.results = {hashlib.sha256(self.text.encode()).hexdigest(): (None, self.text, "a" * 64)}

    def test_formatter_returns_the_actual_measured_text(self):
        counts, proof = cases.syntax_result(self.case, self.results)
        self.assertEqual(counts, {"format": 1})
        self.assertEqual(proof, {"answer": self.text, "syntax": "a" * 64})

    def test_changed_output_is_not_replaced_by_the_reference(self):
        self.case["expected"] += "\n"
        with self.assertRaisesRegex(obs.Difference, "format"):
            cases.syntax_result(self.case, self.results)

    def test_a_rejected_source_has_no_replacement(self):
        self.results[hashlib.sha256(self.text.encode()).hexdigest()] = (None, None, "a" * 64)
        with self.assertRaisesRegex(ValueError, "formatter observation"):
            cases.syntax_result(self.case, self.results)

    def test_missing_formatter_receipt(self):
        counts, proof = cases.syntax_result(self.case, self.results)
        row = {"kind": "format", "input": rebuild.digest(self.case), "evidence": proof, "assertions": counts}
        with self.assertRaisesRegex(ValueError, "formatter assertion"):
            cases.inventory({"fai-fmt::format": {"golden": [self.case]}},
                            {"fai-fmt::format": {"golden": {"observations": [row], "status": "observed"}}})


class WideSignatures(unittest.TestCase):
    def verify(self, target, tail):
        shape = {"reuse": None, "arguments": ["word"], "borrowed": [False], "result": ["result", 6, 0]}
        signature = {"name": "ff_" + hashlib.sha256(b"Reader.take").hexdigest() + "_v_t06",
                     "params": ["i64"], "returns": ["i64"] * 7}
        if tail:
            signature["tail"] = True
        batch = {"target": target, "functions": [{"export": True, "signature": signature}]}
        obs.verify_signature("Reader.take", shape, batch)

    def test_arm64_uses_the_regular_result_registers(self):
        self.verify("aarch64-unknown-linux-gnu", False)

    def test_arm64_rejects_a_seventh_integer_under_tail(self):
        with self.assertRaisesRegex(obs.Difference, "private register convention"):
            self.verify("aarch64-pc-windows-msvc", True)

    def test_x64_requires_the_private_seven_word_convention(self):
        with self.assertRaisesRegex(obs.Difference, "private register convention"):
            self.verify("x86_64-unknown-linux-gnu", False)


class CaptureTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name).resolve()
        self.case = program("scheme", "swap", "'a -> 'b -> 'b * 'a")
        self.path = self.folder / "1.jsonl"
        self.path.write_bytes(rebuild.canonical(self.case) + b"\n")

    def read(self):
        return cases.read_cases(self.folder, "fai-types", ["tests::swap", "tests::solve"])

    def test_retains_unmapped_identity(self):
        self.assertEqual(self.read(), {"tests::solve": [], "tests::swap": [self.case]})

    def test_no_deduplication_of_repeated_invocations(self):
        self.path.write_bytes(self.path.read_bytes() * 2)
        self.assertEqual(self.read()["tests::swap"], [self.case, self.case])

    def test_wrong_binary(self):
        with self.assertRaisesRegex(ValueError, "origin"):
            cases.read_cases(self.folder, "fai-core", ["tests::swap"])

    def test_unknown_test_name(self):
        with self.assertRaisesRegex(ValueError, "identity"):
            cases.read_cases(self.folder, "fai-types", [])

    def test_no_unsupported_phase_fallback(self):
        self.path.write_text(json.dumps({**self.case, "kind": "unhandled"}))
        with self.assertRaisesRegex(ValueError, "assertion"):
            self.read()

    def test_input_labels_are_never_written_as_paths(self):
        label = "<std>/../bad/Prelude.fai"
        fixture = {**self.case, "files": [[label, "// λ\r\n"], ["X", "module X"]], "focus": "X"}
        first, other = cases.write_inputs(self.folder, fixture)
        self.assertEqual((first.read_bytes(), other.read_bytes()), (b"module X", "// λ\r\n".encode()))
        self.assertEqual(set(self.folder.iterdir()), {first, other, self.path})

    def test_synthetic_library_cannot_count_as_a_match(self):
        self.assertEqual(cases.classify([{"unavailable": "synthetic"}]), "unavailable")

    def test_embedded_label_does_not_supply_a_path(self):
        directory = self.folder / "std/core"
        directory.mkdir(parents=True)
        text = "module Prelude\nlet x = 42\n"
        (directory / "Prelude.fai").write_bytes(text.encode())
        label = "<std>/../forged.fai"
        example = {**self.case, "files": [[label, text]], "focus": label, "library": "embedded"}
        self.assertEqual(cases.embedded_module(self.folder, example), "Prelude")
        with self.assertRaisesRegex(ValueError, "unprivileged"):
            cases.write_inputs(self.folder, example)

    def test_different_standard_module_bytes(self):
        directory = self.folder / "std/core"
        directory.mkdir(parents=True)
        (directory / "Prelude.fai").write_bytes(b"module Prelude\n")
        case = {**self.case, "files": [["Main.fai", "module Prelude\nlet x = 42\n"]]}
        with self.assertRaisesRegex(ValueError, "differs"):
            cases.embedded_module(self.folder, case)

    def test_synthetic_module_cannot_be_installed(self):
        with self.assertRaisesRegex(ValueError, "unprivileged"):
            cases.write_inputs(self.folder, {**self.case, "library": "synthetic"})

    def test_empty_verification_does_not_count(self):
        self.assertEqual(cases.classify([]), "unmapped")

    def test_instruction_abi_does_not_assert_the_instruction_shape(self):
        self.assertEqual(cases.classify([{"kind": "instructions"}]), "partial")

    def test_arity_with_verified_ownership_is_still_partial(self):
        observations = [{"kind": "ownership"}, {"kind": "rc"}]
        self.assertEqual(cases.classify(observations, [self.case, self.case]), "partial")

    def test_abi_with_a_named_counterpart_stays_visible(self):
        name = "fai-core::abi::tests::pair"
        row = cases.linked({name: ("partial", "abi")}, {name: {("LayoutTests", "two lanes")}})
        self.assertEqual(row[name], ("partial", "abi,Fai:LayoutTests"))

    def test_specific_observation_on_the_same_definition(self):
        observations = [{"kind": "lower"}, {"kind": "references"}]
        self.assertEqual(cases.classify(observations, [self.case, self.case]), "observed")

    def test_specific_observation_on_another_definition(self):
        observations = [{"kind": "lower"}, {"kind": "references"}]
        other = {**self.case, "name": "other"}
        self.assertEqual(cases.classify(observations, [self.case, other]), "partial")

    def test_specific_observation_on_another_revision(self):
        observations = [{"kind": "lower"}, {"kind": "references"}]
        other = {**self.case, "files": [["Main.fai", "module M\nlet swap x y = (x, y)"]]}
        self.assertEqual(cases.classify(observations, [self.case, other]), "partial")

    def test_one_mismatch_among_matching_results(self):
        self.assertEqual(cases.classify([{"evidence": {}}, {"difference": {"actual": None}}]),
                         "different")

    def test_incomplete_input_inventory(self):
        group = {"tests::swap": [self.case]}
        result = {"status": "observed", "observations": []}
        with self.assertRaisesRegex(obs.Difference, "swap"):
            cases.inventory({"types": group}, {"types": {"tests::swap": result}})

    def test_missing_test_from_registry(self):
        rows = {"fai-types::tests::swap": ("observed", "locals")}
        self.path.write_text(cases.render_inventory(rows))
        with self.assertRaisesRegex(ValueError, "inventory changed"):
            cases.compare_inventory(self.path, {})

    def test_removed_assertion_is_a_change(self):
        self.path.write_text(cases.render_inventory({"A": ("observed", "borrow,ownership")}))
        with self.assertRaisesRegex(ValueError, "inventory changed"):
            cases.compare_inventory(self.path, {"A": ("observed", "ownership")})

    def test_input_nul_does_not_become_a_protocol_field(self):
        with self.assertRaisesRegex(ValueError, "protocol argument"):
            cases.request(None, "inspect", ["\0standard:Prelude"])

    def test_extra_command_in_one_field(self):
        with self.assertRaisesRegex(ValueError, "protocol argument"):
            cases.request(None, "inspect", ["M.f\ncancel"])

    def test_program_must_fault_at_the_array_check(self):
        cases.check_trap(-6, "fai runtime error: array index out of bounds\n", "jit")
        with self.assertRaisesRegex(obs.Difference, "ordinary array bounds fault"):
            cases.check_trap(-6, "fai runtime error: bounds-check elimination unsound\n", "jit")

    def test_successful_program_cannot_report_its_own_bounds_trap(self):
        with self.assertRaises(obs.Difference):
            cases.check_trap(0, "fai runtime error: array index out of bounds\n", "aot")

    def test_arbitrary_crash_cannot_satisfy_the_bounds_test(self):
        with self.assertRaises(obs.Difference):
            cases.check_trap(-11, "", "aot")


class PropertyTests(unittest.TestCase):
    def test_the_dedicated_inference_binary_has_property_names_without_a_prefix(self):
        case = program("generatedCheck", "", [{"answer": "Bool"}, []])
        row = cases.properties({cases.TYPE_PROPERTIES: {"boolean": [case]}})
        self.assertEqual(row["tests"], {"fai-tests::properties::boolean": {"requests": 1, "sources": 1}})

    def test_same_warning_twice_is_distinct_from_one_diagnostic(self):
        warning = ["FAI4002", False, 15, 24]
        with self.assertRaisesRegex(obs.Difference, "diagnostic codes"):
            obs.generated_check([{}, [warning] * 2], [{}, [warning]])

    def test_generated_error_must_keep_its_source_coordinates(self):
        with self.assertRaisesRegex(obs.Difference, "diagnostic codes"):
            obs.generated_check([{}, [["FAI4001", True, 2, 4]]], [{}, [["FAI4001", True, 2, 5]]])

    def test_rejected_match_uses_only_the_diagnostic_declaration(self):
        row = {"ok": False, "module": "P", "bindings": {}, "headers": {"P.f": ["public", True]},
               "diagnostics": [{"path": "M.fai", "span": [15, 16], "message": "missing", "code": "FAI4001"}],
               "warnings": [], "rejectedSignatures": {"P.f": "T -> Int"}}
        source = program("generatedCheck", "", None)
        self.assertEqual(obs.query_answer(source, row, "M.fai"), [{"f": "T -> Int"}, [["FAI4001", True, 15, 16]]])
        row["bindings"]["P.f"] = {"type": "T -> Int"}
        with self.assertRaisesRegex(ValueError, "unverified signature"):
            obs.query_answer(source, row, "M.fai")

    def test_determinism_requires_both_checker_invocations(self):
        item = {"kind": "generatedCheck", "query": True, "expected": [{"answer": "Bool"}, []]}
        result = {"queryAssertions": True, "observations": [{"evidence": {"answer": item["expected"]}}] * 256}
        with self.assertRaisesRegex(obs.Difference, "complete generated trials"):
            cases.check_generated("inference_is_deterministic", [item] * 256, result)

    def test_a_named_unit_case_cannot_replace_a_generated_law(self):
        groups = {"fai-types::prop_tests::symmetric": {("TypeLawTests", "symmetric")}}
        names = {("TypeLawTests", "9:symmetric", "symmetric")}
        with self.assertRaisesRegex(ValueError, "generated Fai property"):
            cases.verify_counterparts(groups, names, properties=[["OtherTests", "symmetric"]])

    def test_a_generated_counterpart_is_verified_at_its_declaring_module(self):
        groups = {"fai-rc::proptests::publication": {("OwnershipLawTests", "publication")}}
        names = {("OwnershipLawTests", "11:publication", "publication")}
        cases.verify_counterparts(groups, names, properties=[["OwnershipLawTests", "publication"]])

    def test_compiler_libraries_include_the_entire_property_catalog(self):
        with patch.object(cases.subprocess, "check_output", return_value="prop_tests::unify: test\n") as command:
            self.assertEqual(cases.selected("fai-types", "binary"), ["prop_tests::unify"])
            self.assertNotIn("--skip", command.call_args.args[0])

    def test_a_mixed_integration_binary_keeps_its_reviewed_selection(self):
        with patch.object(cases.subprocess, "check_output", return_value="ordinary: test\n") as command:
            self.assertEqual(cases.selected("fai-tests::fixtures", "binary"), ["ordinary"])
            self.assertIn("--skip", command.call_args.args[0])

    def test_the_seed_is_pinned_and_external_case_limits_are_removed(self):
        test = "proptests::map"
        with tempfile.TemporaryDirectory() as tmp, \
                patch.dict(cases.os.environ, {"PROPTEST_RNG_SEED": "3", "PROPTEST_CASES": "1",
                                             "FAI_BOOTSTRAP_REPLAY": "/stale"}), \
                patch.object(cases.subprocess, "run") as command:
            command.return_value.returncode = 0
            command.return_value.stdout = f"test {test} ... ok\n".encode()
            command.return_value.stderr = b""
            cases.run_tests(Path(tmp), "fai-codegen", "binary", Path(tmp) / "results", [test])
            args = command.call_args.args[0]
            self.assertIn("--exact", args)
            self.assertNotIn("--skip", args)
            env = command.call_args.kwargs["env"]
            self.assertNotIn("PROPTEST_CASES", env)
            self.assertNotIn("FAI_BOOTSTRAP_REPLAY", env)
            self.assertEqual(env["PROPTEST_RNG_SEED"], "42")
            self.assertEqual(env["PROPTEST_DISABLE_FAILURE_PERSISTENCE"], "1")

    def test_many_queries_on_one_input_are_not_many_property_tests(self):
        sample = program("scheme", "swap", "'a -> 'a")
        groups = {"fai-types": {"prop_tests::symmetric": [sample, sample], "tests::ordinary": [sample],
                                "evidence::proptests::rows": []}}
        summary = cases.properties(groups)
        self.assertEqual(summary, {"count": 2, "recorded": 1, "requests": 2, "seed": 42, "tests": {
            "fai-types::prop_tests::symmetric": {"requests": 2, "sources": 1},
            "fai-types::evidence::proptests::rows": {"requests": 0, "sources": 0},
        }})

    def test_property_from_an_unreviewed_binary_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "property target"):
            cases.properties({"fai-tests::native": {"proptests::test": []}})

    def test_smart_constructor_detection_follows_the_actual_callee(self):
        entry = {"registers": [], "blocks": [{"steps": [
            ["eval", 1, 10, ["call", ["M", "cons"]], [0], None],
        ]}]}
        definition = {"entry": entry, "lambdas": []}
        self.assertEqual(obs.owner_predicate("ownerOp", ["@cons"], definition), ["@cons", True])
        entry["blocks"][0]["steps"][0][3][1][0] = "Other"
        self.assertEqual(obs.owner_predicate("ownerOp", ["@cons"], definition), ["@cons", False])


class ReductionTests(unittest.TestCase):
    def setUp(self):
        self.steps = [["eval", 2, 0, ["part", 0], [1], None], ["eval", 3, 0, ["apply"], [2, 0], None]]
        self.fn = {"id": ["M", "run"], "entry": {"blocks": [{"steps": self.steps}]}}

    def test_an_unboxed_dictionary_can_still_project_its_method(self):
        case = program("choiceAccess", "run", ["(field ", False])
        self.assertEqual(obs.reduced_access(case, self.fn), ["(field ", True])

    def test_an_unrelated_projection_does_not_prove_dynamic_dispatch(self):
        self.steps[1][4] = [1, 0]
        with self.assertRaisesRegex(ValueError, "unrelated to receiver"):
            obs.reduced_access(program("choiceAccess", "run", ["(field ", True]), self.fn)

    def test_another_module_cannot_supply_the_shadowing_operator(self):
        self.steps[1][3] = ["call", ["Prelude", ">>"]]
        case = program("choiceAccess", "run", ["@>>", True])
        self.assertEqual(obs.reduced_access(case, self.fn), ["@>>", False])

    def test_a_retained_function_must_belong_to_the_original_module(self):
        self.steps[1][3] = ["call", ["M", "transform"]]
        case = program("retainedCallee", "run", ["A", "transform", True])
        self.assertEqual(obs.reduced_access(case, self.fn), ["A", "transform", False])

    def test_false_flags_are_never_used_as_predicate_results(self):
        self.steps.extend([["eval", 4, 0, ["closure", 2], [0], None],
                           ["eval", 5, 0, ["make", 0], [4], None]])
        self.assertEqual(obs.reduced_access(program("choiceAccess", "run", ["closure", False]), self.fn),
                         ["closure", True])
        self.assertEqual(obs.reduced_access(program("choiceAccess", "run", ["(data ", False]), self.fn),
                         ["(data ", True])


class ClosurePlacementTests(unittest.TestCase):
    def setUp(self):
        self.steps = [["eval", 1, 0, ["global", ["M", "add"]], [], None],
                      ["eval", 2, 0, ["apply"], [1, 0], None],
                      ["eval", 3, 0, ["closure", 5], [0], None]]
        self.entry = {"blocks": [{"steps": self.steps}], "closures": [[2, "heap"], [3, "stack"]]}

    def query(self, marker, kind="closureAccess"):
        return obs.closure_access(program(kind, "make", [marker, None]), self.entry)[1]

    def test_a_partial_application_is_distinct_from_a_lambda(self):
        self.assertTrue(self.query("(app @add"))
        self.assertFalse(self.query("closure/heap"))

    def test_a_lambda_is_counted_at_its_actual_placement(self):
        self.assertEqual(self.query("closure/stack", "closureAccessCount"), 1)
        self.assertFalse(self.query("app stack"))

    def test_a_different_global_does_not_satisfy_a_partial_target_predicate(self):
        self.steps[0][3][1][1] = "other"
        with self.assertRaisesRegex(obs.Difference, "partial application target"):
            self.query("(app @add")

    def test_a_missing_placement_cannot_prove_a_negative_predicate(self):
        self.entry["closures"].clear()
        with self.assertRaisesRegex(ValueError, "missing or duplicate"):
            self.query("app stack")

    def test_capture_free_data_cannot_claim_a_stack_closure(self):
        self.steps[2][4].clear()
        with self.assertRaisesRegex(ValueError, "capturing closure"):
            self.query("closure/stack")

    def test_the_whole_escape_profile_keeps_the_application_arity(self):
        row = {"definition": {"entry": {"parameters": [0, 1, 2]}}, "escape": [2, "inspected", "retained"]}
        self.assertEqual(obs.storage_answer("escapeArity", row), [2, -1, -2])

    def test_a_boolean_escape_mask_cannot_stand_in_for_an_arity(self):
        row = {"definition": {"entry": {"parameters": [0]}}, "escape": [True]}
        with self.assertRaisesRegex(ValueError, "invalid escape profile"):
            obs.storage_answer("escapeArity", row)


class InlinedLambdaTests(unittest.TestCase):
    def setUp(self):
        self.case = {"test": "escape::tests::saturated_inline_lambda_still_stack_allocates"}
        signature = {"reuse": None, "arguments": ["int"], "borrowed": [False], "result": "int"}
        self.add = ["eval", 2, 0, ["arithmetic", "+"], [0, 1], None]
        steps = [["eval", 1, 0, ["literal", 1], [], None], self.add]
        entry = {"parameters": [0], "closures": [], "signature": signature,
                 "blocks": [{"steps": steps, "exit": ["return", 2]}]}
        self.definition = {"id": ["M", "make"], "entry": entry}
        name = "ff_" + hashlib.sha256(b"M.make").hexdigest() + "_i_i"
        function = {"signature": {"name": name, "params": ["i64"], "returns": ["i64"]}, "export": True}
        self.batch = {"target": "x86_64-unknown-linux-gnu", "functions": [function]}

    def verify(self):
        normal = {"definition": self.definition, "owned": rebuild.digest(self.definition), "typed": "1" * 64,
                  "instructions": self.batch, "batch": rebuild.digest(self.batch)}
        proof = {"storage": {"definition": {"id": ["M", "make"]}}, "inlined": normal,
                 "typed": "1" * 64, "answer": ["closure/stack", True]}
        return obs.placement_after_inlining(self.case, proof)

    def test_the_eliminated_lambda_keeps_the_original_arithmetic(self):
        self.assertEqual(self.verify(), "arithmetic")

    def test_the_wrong_operation_is_not_an_equivalent_inlining(self):
        self.add[3][1] = "-"
        with self.assertRaisesRegex(obs.Difference, "inlined lambda"):
            self.verify()

    def test_an_unapplied_lambda_cannot_disappear(self):
        self.case["test"] = "escape::tests::under_applied_inline_lambda_stays_heap_allocated"
        with self.assertRaisesRegex(ValueError, "lost an escaping closure"):
            self.verify()


class LoopQueryTests(unittest.TestCase):
    def setUp(self):
        self.body = {"steps": [["eval", 3, 0, ["apply"], [0, 2], None],
                               ["eval", 4, 0, ["native", ["set", "dynamic", "checked"]], [1, 2, 3], None]],
                     "exit": ["recur", [0, 4, 3]]}
        self.entry = {"parameters": [0, 1, 2], "counts": [[0, "header"]], "blocks": [self.body]}
        self.row = {"definition": {"entry": self.entry},
                    "loopFacts": {"layout": [True, True, False], "callback": [0, 1]}}

    def test_a_slot_update_preserves_the_source_layout(self):
        self.assertEqual(obs.loop_analysis("loopLayout", self.row), [True, True, False])

    def test_growth_cannot_keep_the_same_layout_proof(self):
        self.body["steps"][1][3][1][0] = "push"
        with self.assertRaisesRegex(obs.Difference, "layout on every edge"):
            obs.loop_analysis("loopLayout", self.row)

    def test_one_replacement_path_invalidates_a_layout_fact(self):
        self.entry["blocks"].append({"steps": [], "exit": ["recur", [0, 2, 1]]})
        with self.assertRaisesRegex(obs.Difference, "layout on every edge"):
            obs.loop_analysis("loopLayout", self.row)

    def test_an_invariant_callback_has_one_arity(self):
        self.assertEqual(obs.loop_analysis("callbackArity", self.row), 1)

    def test_a_mixed_arity_parameter_cannot_be_precomputed(self):
        self.body["steps"].append(["eval", 5, 0, ["apply"], [0, 1, 2], None])
        with self.assertRaisesRegex(obs.Difference, "invariant callback"):
            obs.loop_analysis("callbackArity", self.row)

    def test_a_callback_swapped_at_one_site_is_not_invariant(self):
        self.entry["blocks"].append({"steps": [], "exit": ["recur", [1, 0, 2]]})
        with self.assertRaisesRegex(obs.Difference, "invariant callback"):
            obs.loop_analysis("callbackArity", self.row)

    def test_non_recursive_calls_have_no_loop_entry(self):
        self.body["exit"] = ["return", 3]
        self.row["loopFacts"]["callback"] = None
        self.assertIsNone(obs.loop_analysis("callbackArity", self.row))


class StorageReplayTests(unittest.TestCase):
    def setUp(self):
        self.case = {**program("invariantLoan", "loop", [True, False, False]), "query": True}
        self.shape = {"arguments": ["int", "float", "word"], "borrowed": [False, False, True],
                      "result": "float", "reuse": None}
        self.body = {"label": 0, "steps": [], "exit": ["recur", [8, 9, 2]]}
        self.entry = {"parameters": [0, 1, 2], "blocks": [self.body], "signature": self.shape}
        signature = {"name": "ff_" + hashlib.sha256(b"M.loop").hexdigest() + "_ifb_f",
                     "params": ["i64", "f64", "i64"], "returns": ["f64"]}
        self.row = {"definition": {"id": ["M", "loop"], "entry": self.entry},
                    "batch": {"target": "x86_64-unknown-linux-gnu",
                              "functions": [{"signature": signature, "export": True}]}}
        self.proof = {"storage": self.row, "owned": rebuild.digest(self.row["definition"]),
                      "batch": rebuild.digest(self.row["batch"]), "answer": [True, False, False]}

    def test_borrowed_array_reaches_the_back_edge_with_no_count_operations(self):
        obs.verify_storage(self.case, self.proof)

    def test_another_owner_cannot_replace_a_loop_invariant(self):
        self.body["exit"][1][2] = 4
        self.proof["owned"] = rebuild.digest(self.row["definition"])
        with self.assertRaisesRegex(ValueError, "invariant array owner"):
            obs.verify_storage(self.case, self.proof)

    def test_a_live_drop_must_change_the_reported_fact(self):
        self.body["steps"].append(["drop", 2])
        self.proof["owned"] = rebuild.digest(self.row["definition"])
        with self.assertRaisesRegex(obs.Difference, "storage answer"):
            obs.verify_storage(self.case, self.proof)

    def test_a_changed_borrow_mask_must_match_the_recorded_digest(self):
        self.shape["borrowed"][2] = False
        with self.assertRaisesRegex(obs.Difference, "storage ownership"):
            obs.verify_storage(self.case, self.proof)

    def test_different_native_parameters_cannot_supply_the_observation(self):
        self.row["batch"]["functions"][0]["signature"]["params"].pop()
        self.proof["batch"] = rebuild.digest(self.row["batch"])
        with self.assertRaisesRegex(obs.Difference, "native parameters"):
            obs.verify_storage(self.case, self.proof)

    def test_ownership_assertions_require_each_ordered_request(self):
        test = "update_has_one_hash_and_one_probe_load_per_step"
        group = {test: [{"kind": k, "query": True} for k in ("hashProbe", "hashUpdate")]}
        with self.assertRaisesRegex(obs.Difference, "ownership queries"):
            cases.check_ownership_requests("fai-tests::hash_update", group)

    def test_an_unobserved_ownership_test_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "missing ownership assertion"):
            cases.check_ownership_requests("fai-tests::result_callbacks", {})

    def test_the_complete_builder_must_bound_the_whole_result(self):
        self.row["resultBounds"] = [[{"Param": 0}, {"ResultLen": 0}, 0]]
        self.assertFalse(obs.storage_answer("builderLength", self.row))
        self.row["resultBounds"] = [[{"Param": 0}, {"ResultLen": 4294967295}, 0]]
        self.assertTrue(obs.storage_answer("builderLength", self.row))

    def test_slicing_requires_ownership_of_all_three_arguments(self):
        intrinsic = ["primitive", "fai_bytes_slice", [], [], [True, False, False]]
        self.body["steps"] = [["eval", 5, 0, ["intrinsic", intrinsic], [0, 1, 2], None]]
        self.assertFalse(obs.storage_answer("consumingSlice", self.row))
        intrinsic[-1][0] = False
        self.assertTrue(obs.storage_answer("consumingSlice", self.row))

    def test_a_callback_may_only_use_the_frame_during_its_lifetime(self):
        self.entry["closures"] = [[3, "stack"]]
        self.body["steps"] = [["eval", 3, 0, ["closure", 0], [2], None],
                              ["eval", 4, 0, ["call", ["ResultCallbacks", "invoke"]], [3, 1], None]]
        self.assertTrue(obs.storage_answer("stackCallback", self.row)[1])
        self.body["steps"].reverse()
        self.assertFalse(obs.storage_answer("stackCallback", self.row)[1])
        self.body["steps"].reverse()
        self.entry["closures"] = [[3, "heap"]]
        self.assertFalse(obs.storage_answer("stackCallback", self.row)[1])


class HashQueryTests(unittest.TestCase):
    def setUp(self):
        self.call = ["eval", 7, 0, ["apply"], [1, 2], None]
        self.start = {"label": 0, "steps": [], "exit": ["branch", 3, 1, 2]}
        self.left = {"label": 1, "steps": [self.call], "exit": ["jump", 3, []]}
        self.right = {"label": 2, "steps": [self.call], "exit": ["jump", 3, []]}
        self.done = {"label": 3, "steps": [], "exit": ["return", 7]}
        self.entry = {"parameters": [0, 1], "blocks": [self.start, self.left, self.right, self.done],
                      "signature": {}}

    def test_exclusive_branches_invoke_the_updater_once(self):
        self.assertEqual(obs.callback_count(self.entry, 1), 1)

    def test_a_second_call_on_one_path_is_observable(self):
        self.left["steps"].append(self.call)
        self.assertEqual(obs.callback_count(self.entry, 1), 2)

    def test_an_internal_cycle_cannot_hide_an_extra_call(self):
        self.done["exit"] = ["jump", 1, []]
        with self.assertRaisesRegex(ValueError, "cycle"):
            obs.callback_count(self.entry, 1)

    def test_a_duplicate_label_cannot_replace_a_counted_block(self):
        self.entry["blocks"].append(self.left)
        with self.assertRaisesRegex(ValueError, "duplicate update block"):
            obs.callback_count(self.entry, 1)

    def test_the_probe_reports_both_loads_and_fallback_calls(self):
        self.call[4][0] = 0
        self.start["steps"] = [["eval", 4, 0, ["native", ["get"]], [3, 1], None],
                               ["eval", 5, 0, ["call", ["HashDict", "insert"]], [4], None]]
        row = {"definition": {"entry": self.entry}}
        self.assertEqual(obs.storage_answer("hashProbe", row), [0, 1, True, False, 0])


class WorkerIdentityTests(unittest.TestCase):
    def setUp(self):
        self.worker = "fai-tests::bounds_safety::bounds_worker"
        self.group = {"bounds_worker": []}
        self.rows = {self.worker: ("unmapped", "-")}
        for i in range(17):
            self.group[str(i)] = [program("boundsTrap", str(i), True)]
            self.rows[f"fai-tests::bounds_safety::{i}"] = ("observed", "boundsTrap")

    def parents(self):
        return cases.worker_parents({"fai-tests::bounds_safety": self.group}, self.rows)

    def test_only_the_parent_gets_an_observation(self):
        linked = cases.linked(self.rows, {}, self.parents())
        self.assertEqual(linked[self.worker], ("worker", "verified-parents*17"))

    def test_missing_parent_does_not_qualify(self):
        del self.group["0"]
        with self.assertRaisesRegex(ValueError, "incomplete parent"):
            self.parents()

    def test_another_test_name_is_not_another_worker_input(self):
        self.group["1"] = [{**self.group["0"][0], "test": "a_different_name"}]
        with self.assertRaisesRegex(ValueError, "incomplete parent"):
            self.parents()

    def test_an_incomplete_check_cannot_qualify_a_worker(self):
        self.rows["fai-tests::bounds_safety::0"] = ("partial", "boundsTrap")
        with self.assertRaisesRegex(ValueError, "parent did not verify"):
            self.parents()

    def test_unsupported_fixture_needs_a_named_test(self):
        with self.assertRaisesRegex(ValueError, "needs an observation"):
            cases.linked({"fai-core::tests::new": ("unavailable", "synthetic")}, {})

    def test_new_test_needs_an_observation_or_named_test(self):
        with self.assertRaisesRegex(ValueError, "needs an observation"):
            cases.linked({"fai-codegen::tests::new": ("unmapped", "-")}, {})

    def test_partial_abi_coverage_requires_an_independent_case(self):
        with self.assertRaisesRegex(ValueError, "needs an observation"):
            cases.linked({"fai-core::tests::pair": ("partial", "abi")}, {})

    def test_a_counterpart_preserves_an_ownership_discrepancy(self):
        name = "fai-rc::tests::owner"
        entry = ("different", "ownershipGraph!ordered count operations")
        with self.assertRaisesRegex(ValueError, "needs an observation"):
            cases.linked({name: entry}, {})
        rows = cases.linked({name: entry}, {name: {("OwnershipTests", "two owned uses")}})
        self.assertEqual(rows[name], (entry[0], entry[1] + ",Fai:OwnershipTests"))


class ReplayTests(unittest.TestCase):
    def setUp(self):
        self.test = "tests::swap"
        self.request = program("instructions", "swap", [{"ret": "Uniform"}, False, True])
        self.answers = {"ir": ["function u0:0() {\nblock0:\n    return\n}\n"]}
        self.receipt = {**self.request, "kind": "replayedIr", "expected": self.answers["ir"]}

    def verify(self, log, success=True):
        cases.verify_replay(self.test, [self.request], log, self.answers, True, success)

    def test_original_ir_assertion_received_the_confirmed_text(self):
        self.verify([self.request, self.receipt])

    def test_a_reference_only_invocation_cannot_pass(self):
        with self.assertRaisesRegex(ValueError, "reach the assertion"):
            self.verify([self.request])

    def test_an_early_panic_is_not_an_instruction_difference(self):
        with self.assertRaisesRegex(ValueError, "reach the assertion"):
            self.verify([self.request], False)

    def test_an_unrelated_read_after_an_ir_receipt_cannot_explain_a_failure(self):
        last = program("ownership", "other", None)
        with self.assertRaisesRegex(ValueError, "last measurement"):
            cases.verify_replay(self.test, [self.request, last], [self.request, self.receipt, last],
                                self.answers, True, False)

    def test_altered_ir_is_not_a_match(self):
        with self.assertRaisesRegex(obs.Difference, "delivered measurement"):
            self.verify([self.request, {**self.receipt, "expected": ["function other"]}])

    def test_altered_replay_source_is_not_a_match(self):
        with self.assertRaisesRegex(obs.Difference, "replay inputs"):
            self.verify([{**self.request, "files": [["Main.fai", "module Other"]]}, self.receipt])

    def test_repeated_receipt_is_not_an_extra_assertion(self):
        with self.assertRaisesRegex(obs.Difference, "receipt count"):
            self.verify([self.request, self.receipt, self.receipt])

    def test_an_instruction_receipt_cannot_precede_its_request(self):
        with self.assertRaisesRegex(obs.Difference, "delivered measurement"):
            self.verify([self.receipt, self.request])

    def test_a_late_receipt_is_not_bound_to_its_execution(self):
        request = program("execute", "main", [0, "answer", 42, 0, 0])
        receipt = {**request, "kind": "replayedExecution"}
        answers = {request["files"][0][1]: request["expected"]}
        with self.assertRaisesRegex(obs.Difference, "delivered measurement"):
            cases.verify_replay(self.test, [request] * 2, [request] * 2 + [receipt] * 2, answers, False, True)

    def test_shape_failure_wins_over_the_abi(self):
        self.assertEqual(cases.classify([self.request], [self.request], ir=False), "different")

    def test_original_assertion_augments_the_abi(self):
        self.assertEqual(cases.classify([self.request], [self.request], ir=True), "observed")

    def test_a_matching_shape_cannot_hide_a_different_abi(self):
        delta = {**self.request, "difference": {"observation": "ABI"}}
        self.assertEqual(cases.classify([delta], [self.request], ir=True), "different")

    def test_a_second_allocation_input_is_required(self):
        first = program("execute", "main", [0, "answer", 42, 0, 0])
        recorded = [first, {**first, "kind": "replayedExecution"}]
        answers = {first["files"][0][1]: first["expected"]}
        with self.assertRaisesRegex(obs.Difference, "complete replay"):
            cases.verify_replay(self.test, [first, first], recorded, answers, False, True)


class QueryReplayTests(unittest.TestCase):
    def setUp(self):
        self.request = {**program("scheme", "foo", "Int"), "query": True}
        self.receipt = program("replayedQuery", "foo", ["scheme", "Int"])
        self.reply = {"source": self.request["files"][0][1], "name": "foo", "kind": "scheme",
                      "value": "Int"}

    def test_a_query_receipt_must_follow_its_own_request(self):
        with self.assertRaisesRegex(ValueError, "orphaned"):
            cases.verify_queries("t", [self.request], [self.receipt, self.request], [self.reply], True)

    def test_receipt_for_the_wrong_definition(self):
        log = [self.request, {**self.receipt, "name": "bar"}]
        with self.assertRaisesRegex(obs.Difference, "receipt definition"):
            cases.verify_queries("t", [self.request], log, [self.reply], True)

    def test_receipt_from_another_helper(self):
        log = [self.request, {**self.receipt, "origin": "crates/fai-types/src/other.rs"}]
        with self.assertRaisesRegex(obs.Difference, "receipt origin"):
            cases.verify_queries("t", [self.request], log, [self.reply], True)

    def test_repeated_query_has_one_receipt_per_read(self):
        log = [self.request, self.receipt] * 2
        cases.verify_queries("t", [self.request] * 2, log, [self.reply] * 2, True)

    def test_receipt_must_identify_the_original_query_kind(self):
        log = [self.request, {**self.receipt, "expected": ["helper", "Int"]}]
        with self.assertRaisesRegex(obs.Difference, "receipt kind"):
            cases.verify_queries("t", [self.request], log, [self.reply], True)

    def test_a_passing_query_must_consume_the_final_input(self):
        with self.assertRaisesRegex(obs.Difference, "complete query inputs"):
            cases.verify_queries("t", [self.request] * 2, [self.request, self.receipt], [self.reply] * 2, True)

    def test_a_failed_query_may_stop_immediately_after_its_reply(self):
        cases.verify_queries("t", [self.request] * 2, [self.request, self.receipt], [self.reply] * 2, False)

    def test_a_later_reference_read_cannot_be_a_failed_query_receipt(self):
        last = program("ownership", "other", None)
        with self.assertRaisesRegex(ValueError, "last measurement"):
            cases.verify_queries("t", [self.request, last], [self.request, self.receipt, last], [self.reply], False)

    def test_observation_uses_the_candidate_value(self):
        row = {"module": "M", "bindings": {"M.foo": {"type": "String"}}}
        self.assertEqual(obs.query_answer(self.request, row), "String")

    def test_differing_replies_are_delivered_to_the_original_assertion(self):
        item = {"evidence": {"answer": "String"}, "difference": {"expected": "Int", "actual": "String"}}
        result = {"status": "different", "observations": [item]}
        self.assertEqual(cases.query_replies([self.request], result), [{**self.reply, "value": "String"}])

    def test_missing_reply_cannot_skip_a_passing_assertion(self):
        result = {"status": "observed", "observations": [{"evidence": {}}]}
        with self.assertRaisesRegex(ValueError, "missing measured"):
            cases.query_replies([self.request], result)

    def test_unavailable_query_cannot_use_an_answer_from_another_read(self):
        result = {"status": "different", "observations": [{"difference": {"expected": "Int"}},
                                                            {"evidence": {"answer": "Int"}}]}
        self.assertEqual(cases.query_replies([self.request] * 2, result), [])

    def test_the_native_abi_is_projected_from_the_checked_signature(self):
        signature = {"arguments": ["int", "word"], "result": ["result", 3, 2]}
        row = {"definition": {"entry": {"signature": signature}}}
        self.assertEqual(obs.query_answer(program("abi", "f", {}), row),
                         {"params": ["ScalarInt", "Uniform"], "ret": {"TaggedResult": [3, 2]},
                          "register_abi": True})

    def test_unsupported_register_shapes_fail_closed(self):
        with self.assertRaisesRegex(ValueError, "unexpected query representation"):
            obs.query_rep(["unknown", 2])


class ExpressionTests(unittest.TestCase):
    def setUp(self):
        self.expected = [{"params": [2, 1], "captures": [],
                          "body": {"kind": {"Prim": {"op": "IntAdd", "args": [
                              {"kind": {"Local": 2}}, {"kind": {"Local": 1}}]}}}}]
        self.entry = {"parameters": [0, 1], "captures": [], "registers": [[2, "int"]],
                      "closures": [], "blocks": [{"label": 0, "exit": ["return", 2],
                      "steps": [["eval", 2, 4, ["arithmetic", "+"], [0, 1], None]]}]}
        self.case = program("expression", "add", self.expected)

    def compare(self):
        row = {"definition": {"entry": self.entry, "lambdas": []}}
        return expression.compare(self.case, row, obs.same)

    def test_alpha_renaming_respects_parameter_order(self):
        self.assertEqual(self.compare(), "valueGraph")

    def test_swapping_arguments_changes_the_lowering(self):
        self.entry["parameters"].reverse()
        with self.assertRaisesRegex(obs.Difference, "lowered expression"):
            self.compare()

    def test_a_change_to_the_operator_is_observable(self):
        self.entry["blocks"][0]["steps"][0][3][1] = "-"
        with self.assertRaisesRegex(obs.Difference, "lowered expression"):
            self.compare()

    def immediate(self):
        self.expected[0]["body"]["kind"]["Prim"]["op"] = "Eq"
        self.entry["registers"] = [[0, "word"], [1, "word"], [2, "word"]]
        self.entry["blocks"][0]["steps"][0][3] = ["native", ["immediateCompare", "="]]

    def test_an_immediate_comparison_keeps_the_operand_graph(self):
        self.immediate()
        self.assertEqual(self.compare(), "valueGraph")

    def test_a_changed_immediate_predicate_is_detected(self):
        self.immediate()
        self.entry["blocks"][0]["steps"][0][3][1][1] = "<>"
        with self.assertRaisesRegex(obs.Difference, "lowered expression"):
            self.compare()

    def test_a_raw_immediate_comparison_operand_is_rejected(self):
        self.immediate()
        self.entry["registers"][1][1] = "int"
        with self.assertRaisesRegex(ValueError, "invalid immediate comparison layout"):
            self.compare()

    def test_unobserved_duplicate_addition_is_still_extra_work(self):
        self.entry["registers"].append([3, "int"])
        self.entry["blocks"][0]["steps"].append(["eval", 3, 4, ["arithmetic", "+"], [0, 1], None])
        with self.assertRaisesRegex(obs.Difference, "lowered expression"):
            self.compare()

    def test_a_lifted_argument_is_distinct_from_its_outer_capture(self):
        arg = {"params": [1], "captures": [0]}
        env = expression.inputs(arg, [("arg", 0, 0)], 1)
        self.assertNotEqual(env[0], env[1])

    def test_a_missing_capture_cannot_be_elided(self):
        with self.assertRaisesRegex(ValueError, "missing captured operand"):
            expression.inputs({"params": [], "captures": [7]}, [], 1)


class WireTests(unittest.TestCase):
    def setUp(self):
        self.tag = {"DataTag": {"niche": "A"}}
        self.test = {"Prim": {"op": "Eq", "args": [{"kind": self.tag}, {"kind": {"Lit": {"Int": 1}}}]}}
        self.rust = [{"MakeData": {"niche": "A", "tag": 1}},
                     self.test, {"DataField": {"niche": "A"}}]
        self.fn = {"registers": [[0, "word"], [1, "pointerOption"], [2, "int"], [3, "word"],
                                 [4, "int"], [5, "word"]],
                   "blocks": [{"steps": [["eval", 1, 0, ["tagged", 1], [0], None],
                                         ["eval", 2, 0, ["tag", ["general"]], [1], None],
                                         ["eval", 4, 0, ["literal", 1], [], None],
                                         ["eval", 5, 0, ["compare", "="], [4, 2], None],
                                         ["eval", 3, 0, ["payload"], [1], None]]}]}

    def test_niche_is_on_the_source_of_a_read_and_result_of_a_constructor(self):
        obs.option_wire(self.rust, self.fn)

    def test_an_incorrect_marker_changes_the_wire_observation(self):
        self.fn["registers"][1][1] = "option"
        with self.assertRaisesRegex(obs.Difference, "serialized option layouts"):
            obs.option_wire(self.rust, self.fn)

    def test_a_missing_projection_cannot_be_counted_as_a_round_trip(self):
        self.fn["blocks"][0]["steps"].pop()
        with self.assertRaisesRegex(obs.Difference, "serialized option layouts"):
            obs.option_wire(self.rust, self.fn)

    def test_hoisted_tag_has_to_reach_both_tests(self):
        self.rust.append(self.test)
        with self.assertRaisesRegex(obs.Difference, "serialized option layouts"):
            obs.option_wire(self.rust, self.fn)
        self.fn["blocks"][0]["steps"].append(["eval", 6, 0, ["compare", "="], [2, 4], None])
        obs.option_wire(self.rust, self.fn)

    def test_inverting_the_niche_test_changes_the_observation(self):
        self.fn["blocks"][0]["steps"][2][3][1] = 0
        with self.assertRaisesRegex(obs.Difference, "serialized option layouts"):
            obs.option_wire(self.rust, self.fn)

    def test_shadowing_the_string_operator_does_not_resolve_to_the_primitive(self):
        word = {"kind": {"Lit": {"Str": [97]}}, "ty": "Str"}
        target = {"module": "M", "name": "++"}
        call = {"func": {"kind": {"Global": target}}, "args": [word, word]}
        functions = [{"captures": [], "params": [], "body": {"kind": {"App": call}, "ty": "Str"}}]
        self.assertEqual(expression.reference(functions)[0][:2], ("apply", ("global", "M", "++")))
        target["module"] = "Prelude"
        self.assertEqual(expression.reference(functions)[0], ("StrConcat", ("text", "a"), ("text", "a")))

    def test_native_bytes_are_returned_in_their_original_order(self):
        raw = b'{"version":1,"blocks":[[1,0]]}'
        item = {"batchDigest": obs.hashlib.sha256(raw).hexdigest(), "batch": json.loads(raw)}
        self.assertEqual(obs.instruction_bytes(item), raw)

    def test_even_valid_instructions_cannot_be_substituted(self):
        raw = b'{"version":1,"blocks":[[1,0]]}'
        item = {"batchDigest": obs.hashlib.sha256(raw).hexdigest(), "batch": json.loads(raw)}
        item["batch"]["blocks"][0].reverse()
        with self.assertRaisesRegex(obs.Difference, "instruction transport"):
            obs.instruction_bytes(item)


class OwnerPredicateTests(unittest.TestCase):
    def setUp(self):
        self.first = ["eval", 3, 10, ["native", ["slice"]], [0, 1, 2], None]
        self.last = ["eval", 4, 11, ["native", ["sliceOwned"]], [0, 1, 2], None]
        self.registers = {0: "int", 1: "int", 2: "word", 3: "word", 4: "word"}
        self.block = {"steps": [self.first, self.last]}
        self.entry = {"registers": list(self.registers.items()), "parameters": [0, 1, 2], "blocks": [self.block]}
        self.definition = {"entry": self.entry, "lambdas": []}

    def test_slice_ownership_changes_only_the_buffer_loan(self):
        for_op = ownership.access(self.first[3], self.first[4], {})
        self.assertEqual(for_op, [False, False, True])
        self.assertEqual(ownership.access(self.last[3], self.last[4], {}), [False] * 3)

    def test_invalid_slice_bound_layout(self):
        with self.assertRaisesRegex(ValueError, "raw bounds"):
            ownership.group(self.last[3], [2, 1, 0], "word", self.registers)

    def test_the_owned_variant_counts_towards_both_predicates(self):
        self.assertEqual(obs.owner_predicate("ownerOpCount", ["bytesSlice"], self.definition), ["bytesSlice", 2])
        self.assertEqual(obs.owner_predicate("ownerOpCount", ["bytesSliceOwned"], self.definition), ["bytesSliceOwned", 1])

    def test_the_last_use_cannot_be_exchanged_with_an_earlier_loan(self):
        needles = ["bytesSlice", "bytesSliceOwned"]
        self.assertEqual(obs.owner_predicate("ownerOpOrder", needles, self.definition), [*needles, True])
        self.block["steps"].reverse()
        self.assertEqual(obs.owner_predicate("ownerOpOrder", needles, self.definition), [*needles, False])

    def test_unshared_integer_conversions_are_implicit(self):
        self.block["steps"] = [["eval", 3, 8, ["box"], [1], None]]
        self.assertEqual(obs.owner_predicate("ownerOp", ["intBox"], self.definition), ["intBox", False])
        self.block["steps"].append(["dup", 3])
        self.assertEqual(obs.owner_predicate("ownerOp", ["intBox"], self.definition), ["intBox", True])

    def test_native_result_has_one_owner_and_a_separate_tag(self):
        op = ["native", ["regexSliceParts"]]
        ownership.group(op, [2, 3, 4], "result", self.registers)
        self.assertEqual(ownership.access(op, [2, 3, 4], {}), [True, False, False])
        with self.assertRaisesRegex(ValueError, "owned payload"):
            ownership.group(op, [2, 3, 4], "word", self.registers)

    def test_unrecognized_text_does_not_make_an_absence_assertion_pass(self):
        with self.assertRaisesRegex(ValueError, "unknown ownership"):
            obs.owner_predicate("ownerOp", ["unknown"], self.definition)


class PayloadGuardTests(unittest.TestCase):
    def setUp(self):
        self.bit = ["eval", 2, 1, ["native", ["payloadBit"]], [1], None]
        self.flag = ["eval", 4, 1, ["compare", "="], [3, 2], None]
        self.blocks = {
            0: {"steps": [self.bit, ["eval", 3, 1, ["literal", 0], [], None], self.flag],
                "exit": ["branch", 4, 1, 2]},
            1: {"steps": [["eval", 5, 2, ["native", ["payloadInt"]], [1], None]],
                "inherited": [1], "exit": ["return", 5]},
            2: {"steps": [], "exit": ["trap"]},
        }

    def test_success_only(self):
        ownership.payload_guards(self.blocks)
        self.assertEqual(ownership.access(self.bit[3], self.bit[4], {}), [True])

    def test_no_other_way_into_a_load(self):
        self.blocks[2]["exit"] = ["jump", 1, []]
        with self.assertRaisesRegex(ValueError, "unguarded result payload"):
            ownership.payload_guards(self.blocks)

    def test_check_the_same_owner(self):
        self.bit[4] = [0]
        with self.assertRaisesRegex(ValueError, "payload discriminator"):
            ownership.payload_guards(self.blocks)

    def test_inverted_guard(self):
        self.flag[3] = ["compare", "<>"]
        with self.assertRaisesRegex(ValueError, "payload discriminator"):
            ownership.payload_guards(self.blocks)


class ReleaseEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.array = app("Array", app("Bool"))
        self.view = {"signature": [1, app("->", self.array, app("!"), app("Unit")), app("!"), "public"],
                     "boxed": []}
        self.fn = {"parameters": [4], "registers": [[4, "word"]], "counts": [[4, "arrayLeaf"]]}

    def test_an_immediate_buffer_needs_no_child_releases(self):
        ownership.check_parameters(self.view, self.fn)

    def test_a_full_width_element_needs_a_child_scan(self):
        self.view["signature"][1][2][0] = app("Array", app("Int"))
        with self.assertRaisesRegex(ValueError, "wrong release"):
            ownership.check_parameters(self.view, self.fn)

    def test_an_outer_buffer_owns_its_child_buffers(self):
        self.view["signature"][1][2][0] = app("Array", self.array)
        with self.assertRaisesRegex(ValueError, "wrong release"):
            ownership.check_parameters(self.view, self.fn)

    def test_slot_classes_use_canonical_label_order(self):
        record = app("#=a,b,c", app("Int"), app("Bool"), var(4))
        self.assertEqual(ownership.parameter_class(record, []), ["fixed", "int", "immediate", "dynamic"])

    def test_option_markers_have_distinct_layouts(self):
        ownership.group(["optionCast"], [0], "pointerOption", {0: "option"})
        with self.assertRaisesRegex(ValueError, "option conversion"):
            ownership.group(["optionCast"], [0], "pointerOption", {0: "word"})


def var(n):
    return ["parameter", n]


def app(name, *args):
    return ["apply", name, list(args)]


class SolverTests(unittest.TestCase):
    def setUp(self):
        self.row = {"bindings": {"M.f": {
            "type": "'a -> 'b -> 'b * 'a", "locals": [["x", "'a"], ["y", "'a"], ["p", "'a * 'b"]],
            "shared": ["'b", "'c", "'c * 'b"], "solved": [var(5), var(2), app("*", var(2), var(5))],
            "value": app("->", var(5), app("!"), app("->", var(2), app("!"), app("*", var(2), var(5))))}},
            "module": "M", "diagnostics": [], "warnings": []}
        self.expected = {"f": {"value": self.row["bindings"]["M.f"]["value"],
                               "locals": [["p", app("*", var(1), var(0))],
                                          ["x", var(0)], ["y", var(1)]]}}

    def test_consistent_renaming_of_all_locals(self):
        self.assertEqual(obs.fixture_types(self.row, self.expected), {"signatures": 1, "binders": 3})

    def test_swapped_variable_sharing(self):
        self.row["bindings"]["M.f"]["solved"][2] = app("*", var(5), var(2))
        with self.assertRaisesRegex(obs.Difference, "shared types"):
            obs.fixture_types(self.row, self.expected)

    def test_different_nominal_declaring_modules(self):
        with self.assertRaises(obs.Difference):
            obs.same("nominal type", obs.solved([app("Card.Suit")]), obs.solved([app("HandEval.Suit")]))

    def test_field_order_is_significant(self):
        with self.assertRaises(obs.Difference):
            obs.same("layout", obs.solved([app("#=x,y", app("Int"), app("Float"))]),
                     obs.solved([app("#=y,x", app("Float"), app("Int"))]))

    def test_separate_row_tails(self):
        with self.assertRaises(obs.Difference):
            obs.same("rows", obs.solved([app("#+x", var(1), var(2)), app("#+x", var(1), var(3))]),
                     obs.solved([app("#+x", var(1), var(2)), app("#+x", var(1), var(2))]))

    def test_per_local_alpha_renaming_would_lose_identity(self):
        expected = {"x": "'a", "y": "'b", "p": "'a * 'b"}
        with self.assertRaisesRegex(obs.Difference, "locals"):
            obs.frontend(program("locals", "f", expected), self.row, "Main.fai")

    def test_declared_scheme_is_separate_from_local_inference(self):
        assertions = [{"Type": {"name": "f", "rendered": "'a -> 'b -> 'b * 'a"}},
                      {"Local": {"func": "f", "var": "x", "rendered": "Int"}}]
        with self.assertRaisesRegex(obs.Difference, "local:f.x"):
            obs.annotations(self.row, [], assertions)

    def test_empty_annotations_require_a_clean_file(self):
        with self.assertRaisesRegex(obs.Difference, "implicit clean"):
            obs.annotations(self.row, [("error", "FAI3001", 0, 1)], [])

    def test_diagnostic_severity_is_checked(self):
        with self.assertRaises(obs.Difference):
            obs.annotations(self.row, [("warning", "FAI2010", 0, 1)], [{"Error": "FAI2010"}])

    def test_same_code_but_moved_range(self):
        self.row["diagnostics"] = [{"path": "Main.fai", "code": "FAI3001", "span": [7, 8], "message": "x"}]
        case = program("fixture", "Err.fai", [[{"Error": "FAI3001"}], [["error", "FAI3001", 6, 7]], None])
        with self.assertRaisesRegex(obs.Difference, "located"):
            obs.frontend(case, self.row, "Main.fai")

    def test_extra_diagnostic_in_count_annotation(self):
        with self.assertRaisesRegex(obs.Difference, "count"):
            obs.annotations(self.row, [("error", "FAI3001", 0, 1)] * 2,
                             [{"Count": {"severity": "error", "n": 1}}])

    def test_repeated_uses_of_one_private_name_have_distinct_ranges(self):
        self.row["diagnostics"] = [{"path": "Main.fai", "code": "FAI2015", "span": span, "message": "private"}
                                   for span in ([7, 8], [10, 11])]
        first = ["FAI2015", 7, 8, "private"]
        expected = [first, first, ["FAI2015", 10, 11, "private"]]
        case = program("diagnostics", "", expected)
        obs.frontend(case, self.row, "Main.fai")
        self.row["diagnostics"].pop()
        with self.assertRaisesRegex(obs.Difference, "diagnostics"):
            obs.frontend(case, self.row, "Main.fai")

    def test_local_types_must_preserve_the_permutation_of_parameters(self):
        row = {"definition": {"entry": {"signature": {}, "blocks": []}}, "typed": {
            "parameters": [[0, ["bind", 0]], [1, ["bind", 1]]], "root": 4,
            "nodes": [[2, ["local", 1]], [3, ["local", 0]], [4, ["tuple", [2, 3]]]],
            "source": {"locals": [[0, 0], [1, 1]], "terms": [[2, 1], [3, 0]], "types": [var(5), var(2)]}}}
        case = program("permutation", "swap", [1, 0])
        obs.backend(case, row)
        row["typed"]["source"]["terms"][0][1] = 0
        with self.assertRaisesRegex(obs.Difference, "argument type"):
            obs.backend(case, row)

    def test_diagnostic_in_dependency_does_not_satisfy_focus(self):
        self.row["diagnostics"] = [{"path": "Other.fai", "code": "FAI3001", "span": [7, 8], "message": "x"}]
        with self.assertRaises(obs.Difference):
            obs.frontend(program("check", "", ["FAI3001"]), self.row, "Main.fai")

    def test_unresolved_local(self):
        with self.assertRaisesRegex(ValueError, "unresolved"):
            obs.solved([["unresolved", 5]])


class SlotTransferTests(unittest.TestCase):
    def setUp(self):
        self.take = ["eval", 4, 0, ["native", ["takeSlot", "uniform", "proven"]], [3, 0], None]
        self.put = ["eval", 5, 0, ["native", ["putSlot", "uniform", "proven"]], [3, 0, 4], None]
        self.block = {"label": 0, "steps": [self.take, self.put], "exit": ["recur", [0, 1, 2, 5]]}
        self.fn = {"parameters": [0, 1, 2, 3], "blocks": [self.block], "id": -1, "captures": []}
        self.types = {0: "int", 1: "int", 2: "int", 3: "word", 4: "word", 5: "word"}
        self.source = ["eval", 7, 0, ["native", ["unique"]], [0], None]
        self.invoke = ["eval", 8, 0, ["call", ["M", "f$loop$5"]], [1, 2, 1, 7], None]
        self.caller = {"blocks": [{"steps": [self.source, self.invoke], "exit": ["return", 8]}]}

    def verify(self):
        ownership.moves(self.fn, self.types, {0: self.block}, set())

    def test_transfer_reaches_the_back_edge_of_a_private_map(self):
        self.verify()
        self.assertEqual(ownership.exclusive_calls(self.caller), {"M.f$loop$5"})

    def test_a_retained_reference_invalidates_exclusivity(self):
        self.caller["blocks"][0]["steps"].insert(1, ["dup", 7])
        self.assertFalse(ownership.exclusive_calls(self.caller))

    def test_another_buffer_cannot_replace_the_unique_copy(self):
        self.invoke[4][-1] = 0
        self.assertFalse(ownership.exclusive_calls(self.caller))

    def test_cannot_observe_an_open_array(self):
        self.block["steps"].insert(1, ["eval", 6, 0, ["native", ["length"]], [3], None])
        with self.assertRaisesRegex(ValueError, "exposed private array"):
            self.verify()

    def test_change_of_index_is_rejected(self):
        self.put[4][1] = 1
        with self.assertRaisesRegex(ValueError, "changed buffer or index"):
            self.verify()

    def test_missing_restoration_is_rejected(self):
        self.block["steps"].pop()
        with self.assertRaisesRegex(ValueError, "unrestored"):
            self.verify()

    def test_entry_mask_cannot_lend_the_array_to_a_moving_loop(self):
        with self.assertRaisesRegex(ValueError, "owned buffer"):
            ownership.moves(self.fn, self.types, {0: self.block}, {3})

    def test_role_of_a_generated_loop_is_checked_independently_of_its_caller(self):
        caller = {"entry": {"blocks": self.caller["blocks"]}, "lambdas": []}
        body = {"entry": self.fn, "lambdas": []}
        row = {"definition": caller, "generated": {"M.f$loop$5": {"definition": body}}}
        self.assertTrue(obs.pipeline_access(row, "arrayUnique", False))
        self.assertTrue(obs.pipeline_access(row, "arrayPut", True))
        self.assertFalse(obs.pipeline_access(row, "arrayTake", False))
        self.assertFalse(obs.pipeline_access(row, "arrayGet", True))


class VariantTests(unittest.TestCase):
    def setUp(self):
        shape = {"arguments": ["int"], "result": "int", "borrowed": [False]}
        self.control = {"definition": {"entry": {"signature": shape},
                                       "calls": [[["M", "f$loop$-2"], shape]]}}
        self.leaf = {"definition": {"entry": {"signature": shape}, "calls": []}}
        self.row = {"definition": {"calls": [[["M", "f$loop$-1"], shape]]},
                    "generated": {"M.f$loop$-1": self.control, "M.f$loop$-2": self.leaf}}

    def test_derived_entry_can_call_another_level_and_itself(self):
        self.leaf["definition"]["calls"] = self.control["definition"]["calls"]
        obs.generated_calls("M.f", self.row)

    def test_intermediate_call_must_have_the_actual_abi(self):
        self.control["definition"]["calls"][0][1] = {"arguments": ["int", "int"], "result": "int"}
        with self.assertRaisesRegex(obs.Difference, "generated call convention"):
            obs.generated_calls("M.f", self.row)

    def test_missing_intermediate_entry_is_rejected(self):
        del self.row["generated"]["M.f$loop$-2"]
        with self.assertRaisesRegex(obs.Difference, "missing generated entry"):
            obs.generated_calls("M.f", self.row)

    def test_unreachable_variant_is_rejected(self):
        self.control["definition"]["calls"] = []
        with self.assertRaisesRegex(obs.Difference, "generated loops"):
            obs.generated_calls("M.f", self.row)


class BackendTests(unittest.TestCase):
    def setUp(self):
        self.block = {"label": 0, "params": [0], "inherited": [], "exit": ["return", 1],
                      "storage": [], "free": [[], []],
                      "steps": [["eval", 2, 41, ["field", 0, 1], [0], None],
                                ["reset", 0], ["eval", 1, 42, ["make", 1], [2], 0]]}
        self.entry = {"id": -1, "signature": {"arguments": ["word"], "borrowed": [False],
                                              "result": "word", "reuse": None}, "blocks": [self.block],
                       "captures": [], "parameters": [0], "loans": [], "cursors": [],
                      "registers": [[0, "word"], [1, "word"], [2, "word"]]}
        self.row = {"definition": {"id": ["M", "f"], "entry": self.entry, "lambdas": [], "calls": []}}
        self.audit = [{"id": -1, "borrowed": [False], "blocks": [
            {"id": 0, "params": [0],
             "steps": [{"eval": {"result": 2, "raw": False, "operands": [[0, True]], "reuse": None}},
                       {"reset": [0, 0x40000000]},
                       {"eval": {"result": 1, "raw": False, "operands": [[2, False]], "reuse": 0x40000000}}],
             "paths": [{"drops": [], "transfers": [1]}]}]}]

    def test_real_reuse_token_must_reach_constructor(self):
        obs.backend(program("reuse", "f", True), self.row)
        self.block["steps"][-1][-1] = None
        with self.assertRaises(obs.Difference):
            obs.backend(program("reuse", "f", True), self.row)

    def test_compiled_owners_match_the_independent_verifier_input(self):
        expected = {"M.f": {"projection": qualification.rebuild.digest([ownership.project(self.entry, {})])}}
        qualification.check_projection(expected, {"M.f": self.audit, "M.unreachable": []})

    def test_a_missing_compiled_owner_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "omitted linked code"):
            qualification.check_projection({"M.f": {}}, {"M.unreachable": self.audit})

    def test_equal_block_counts_cannot_disguise_changed_ownership(self):
        expected = {"M.f": {"projection": qualification.rebuild.digest(self.audit)}}
        self.audit[0]["blocks"][0]["paths"][0]["transfers"] = [0]
        with self.assertRaisesRegex(ValueError, "compiled ownership operations"):
            qualification.check_projection(expected, {"M.f": self.audit})

    def test_incoming_token_does_not_fake_local_reuse(self):
        self.block["steps"][-1][-1] = "incoming"
        with self.assertRaises(obs.Difference):
            obs.backend(program("reuse", "f", True), self.row)

    def split(self):
        self.block["steps"].pop()
        self.block.update(exit=["branch", 2, 1, 2], yes=[], no=[], free=[[], [0]])
        keep = {"label": 1, "params": [], "inherited": [2], "exit": ["return", 1],
                "storage": [[0, 1]], "free": [[], []],
                "steps": [["eval", 1, 42, ["make", 1], [2], 0]]}
        skip = {"label": 2, "params": [], "inherited": [2], "exit": ["return", 2],
                "storage": [], "free": [[], []], "steps": []}
        self.entry["blocks"].extend([keep, skip])
        return keep

    def test_an_edge_can_transfer_a_token_or_release_it(self):
        self.split()
        data = ownership.project(self.entry, {})
        self.assertEqual(data["blocks"][0]["paths"],
                         [{"transfers": [ownership.RESET, 2], "drops": []},
                          {"transfers": [2], "drops": [ownership.RESET]}])

    def test_missing_token_on_one_branch(self):
        self.split()
        self.block["free"] = [[], []]
        with self.assertRaisesRegex(ValueError, "unbalanced token"):
            ownership.project(self.entry, {})

    def test_a_new_token_cannot_appear_at_a_join(self):
        keep = self.split()
        keep["storage"][0][0] = 8
        with self.assertRaisesRegex(ValueError, "unbalanced token"):
            ownership.project(self.entry, {})

    def test_a_token_cannot_be_retyped_between_blocks(self):
        keep = self.split()
        keep["storage"][0][1] = 2
        with self.assertRaisesRegex(ValueError, "mismatched width"):
            ownership.project(self.entry, {})

    def two_tokens(self):
        keep = self.split()
        self.entry["signature"]["reuse"] = 1
        self.block["storage"] = [["incoming", 1]]
        keep["storage"].append(["incoming", 1])
        keep["free"][0] = ["incoming"]
        self.block["free"][1].append("incoming")
        return keep

    def test_two_storage_slots_transfer_in_successor_order(self):
        self.two_tokens()
        result = ownership.project(self.entry, {})
        self.assertEqual(result["blocks"][0]["paths"], [
            {"transfers": [ownership.RESET, ownership.INCOMING, 2], "drops": []},
            {"transfers": [2], "drops": [ownership.RESET, ownership.INCOMING]}])
        self.assertEqual(result["blocks"][1]["params"], [ownership.RESET, ownership.INCOMING, 2])

    def test_extra_storage_slot_must_be_consumed_on_every_edge(self):
        self.two_tokens()
        self.block["free"][1].pop()
        with self.assertRaisesRegex(ValueError, "unbalanced token"):
            ownership.project(self.entry, {})

    def test_two_identical_token_arguments_are_not_one_owner(self):
        keep = self.two_tokens()
        keep["storage"].append(["incoming", 1])
        with self.assertRaisesRegex(ValueError, "duplicate storage"):
            ownership.project(self.entry, {})

    def test_cleanup_cannot_free_the_same_storage_twice(self):
        self.two_tokens()
        self.block["free"][1].append("incoming")
        with self.assertRaisesRegex(ValueError, "free of an unavailable"):
            ownership.project(self.entry, {})

    def test_a_fourth_storage_register_is_outside_the_budget(self):
        with self.assertRaisesRegex(ValueError, "slot count"):
            ownership.storage({"storage": [[i, 4] for i in range(4)]})

    def scan(self):
        self.entry["signature"]["borrowed"] = [True]
        self.entry["loans"] = [0, 2]
        self.entry["cursors"] = [0, 2]
        self.block["steps"] = [["eval", 2, 41, ["field", 1, 2], [0], None]]
        self.block["exit"] = ["recur", [2]]

    def test_cursor_tail_is_lent_through_the_back_edge(self):
        self.scan()
        checked = ownership.project(self.entry, {})
        self.assertEqual(checked["blocks"][0]["paths"], [{"transfers": [0, 2], "drops": []}])

    def test_a_list_head_cannot_become_a_borrowed_tail(self):
        self.scan()
        self.block["steps"][0][3][1] = 0
        with self.assertRaisesRegex(ValueError, "list tail"):
            ownership.project(self.entry, {})

    def test_a_cursor_needs_an_external_root(self):
        self.scan()
        self.entry["signature"]["borrowed"] = [False]
        with self.assertRaisesRegex(ValueError, "borrowed root"):
            ownership.project(self.entry, {})

    def test_tree_edges_must_be_proven_uniform(self):
        self.scan()
        self.entry.update(tree=0, projections=[[2, False]])
        self.block["steps"][0][3] = ["field", 3, 4]
        self.assertEqual(ownership.project(self.entry, {})["blocks"][0]["paths"][0]["transfers"], [0, 2])
        self.entry["projections"] = []
        with self.assertRaisesRegex(ValueError, "unproved tree projection"):
            ownership.project(self.entry, {})

    def test_an_opaque_input_does_not_imply_tree_retention(self):
        self.scan()
        self.entry.update(tree=0, counts=[[0, "tag"]])
        tree = ["apply", "M.Tree", []]
        signature = ["apply", "->", [tree, None, ["apply", "Bool", []]]]
        view = {"signature": [1, signature, None, None], "boxed": [], "plain": []}
        with self.assertRaisesRegex(ValueError, "resource-free physical input"):
            ownership.check_parameters(view, self.entry)
        view["plain"].append(tree)
        ownership.check_parameters(view, self.entry)

    def lend(self):
        self.entry.update(loans=[2, 3], peeks=[[2, 0], [3, 0]], projections=[[3, False]])
        self.entry["registers"].extend([[3, "word"], [4, "int"]])
        self.block["steps"] = [
            ["eval", 4, 12, ["literal", 0], [], None],
            ["eval", 2, 13, ["native", ["get", "uniform", "checked"]], [0, 4], None],
            ["eval", 3, 14, ["field", 0, 1], [2], None],
            ["eval", 1, 15, ["compare", "="], [3, 3], None],
            ["drop", 0],
        ]

    def test_both_borrowed_descendants_reach_the_interpreter(self):
        self.lend()
        checked = ownership.project(self.entry, {})
        self.assertEqual(checked["blocks"][0]["paths"], [{"transfers": [1, 2, 3], "drops": []}])

    def test_a_borrowed_slot_and_its_component_are_distinct_accesses(self):
        self.lend()
        definition = self.row["definition"]
        self.assertTrue(obs.slot_access(definition, "arrayPeek"))
        self.assertTrue(obs.slot_access(definition, "dataPeek"))
        self.assertFalse(obs.slot_access(definition, "(field 0"))
        self.entry["peeks"].pop()
        self.assertFalse(obs.slot_access(definition, "dataPeek"))
        self.assertTrue(obs.slot_access(definition, "(field 0"))

    def test_component_join_uses_a_real_block_parameter(self):
        self.assertEqual(obs.cell_access(self.entry, "letmany"), 0)
        self.entry["registers"].append([4, ["fields", 2]])
        self.entry["blocks"].append({"params": [4], "steps": []})
        self.assertEqual(obs.cell_access(self.entry, "letmany"), 1)

    def test_a_projection_counts_as_an_acquisition_only_for_an_owned_group(self):
        self.assertEqual(obs.cell_access(self.entry, "dup "), 0)
        self.block["steps"][0][3] = ["part", 0]
        self.assertEqual(obs.cell_access(self.entry, "dup "), 1)

    def test_dead_or_duplicated_callback_applications_change_the_measurement(self):
        self.assertEqual(obs.cell_access(self.entry, "(app %"), 0)
        self.block["steps"].extend([["eval", 4, 1, ["apply"], [2, 1], None],
                                    ["eval", 5, 1, ["apply"], [2, 4], None]])
        self.assertEqual(obs.cell_access(self.entry, "(app %"), 2)

    def test_a_field_inspection_requires_the_outer_array(self):
        self.lend()
        self.block["steps"].insert(3, self.block["steps"].pop())
        with self.assertRaisesRegex(ValueError, "outlives its owner"):
            ownership.project(self.entry, {})

    def test_a_slot_cannot_be_returned_without_acquiring_ownership(self):
        self.lend()
        self.block["exit"] = ["return", 2]
        with self.assertRaisesRegex(ValueError, "escaped its lifetime"):
            ownership.project(self.entry, {})

    def test_a_nested_field_needs_its_own_layout_evidence(self):
        self.lend()
        self.entry["projections"] = []
        with self.assertRaisesRegex(ValueError, "missing uniform slot"):
            ownership.project(self.entry, {})

    def test_a_generic_float_slot_cannot_be_peeked(self):
        self.lend()
        self.block["steps"][1][3][1][1] = "dynamic"
        with self.assertRaisesRegex(ValueError, "missing uniform slot"):
            ownership.project(self.entry, {})

    def test_the_root_must_survive_the_whole_borrowing_call(self):
        self.lend()
        self.block["steps"][3][3:5] = [["call", ["M", "f"]], [3, 0]]
        with self.assertRaisesRegex(ValueError, "outlives its owner"):
            ownership.project(self.entry, {("M", "f"): {"borrowed": [True, False]}})

    def test_a_duplicate_cannot_mask_a_slot_transfer(self):
        self.lend()
        self.block["steps"].insert(3, ["dup", 3])
        with self.assertRaisesRegex(ValueError, "count operation"):
            ownership.project(self.entry, {})

    def test_no_reuse_includes_no_reset(self):
        self.block["steps"].pop()
        with self.assertRaisesRegex(obs.Difference, "no reset"):
            obs.backend(program("reuse", "f", False), self.row)

    def test_loop_kind_separates_destination_passing(self):
        self.block["exit"] = ["recur", [0]]
        with self.assertRaises(obs.Difference):
            obs.backend(program("loop", "f", "link"), self.row)

    def test_wrong_argument_representation(self):
        abi = {"params": ["ScalarInt"], "ret": "Uniform", "register_abi": True}
        with self.assertRaisesRegex(obs.Difference, "ABI"):
            obs.backend(program("abi", "f", abi), self.row)

    def test_borrow_mask_is_not_a_count(self):
        self.entry["signature"]["borrowed"] = [True, False]
        with self.assertRaises(obs.Difference):
            obs.backend(program("borrow", "f", [False, True]), self.row)

    def test_an_applied_parameter_needs_runtime_arity_evidence(self):
        self.row["escape"] = [1, "retained", "inspected"]
        obs.backend(program("escape", "f", [True, True, False]), self.row)
        with self.assertRaisesRegex(obs.Difference, "escape"):
            obs.backend(program("escape", "f", [False, True, False]), self.row)

    def test_malformed_escape_profile(self):
        self.row["escape"] = [True]
        with self.assertRaisesRegex(ValueError, "escape requirement"):
            obs.backend(program("escape", "f", [True]), self.row)

    def test_missing_frame_descriptor_despite_a_stack_claim(self):
        self.entry["closures"] = [[1, "stack"]]
        self.block["steps"] = [["eval", 1, 42, ["closure", 7], [0], None]]
        ops = [{"address": "lambda_7"}, {"stack": 2}, {"address": "FAI_STACK_CLOSURE_DESC"}]
        machine = {"export": True, "slots": [8, 8, 56], "blocks": [{"ops": ops}]}
        self.row["batch"] = {"functions": [machine]}
        obs.storage(self.row, "stack")
        ops.pop()
        with self.assertRaisesRegex(obs.Difference, "frame descriptor"):
            obs.storage(self.row, "stack")

    def test_a_guarded_read_must_still_load_the_element(self):
        self.block["steps"] = [["eval", 1, 42, ["native", ["get", "integer", "proven"]], [0, 2], None]]
        ops = [{"load": ["i64", 0, 24]}, {"load": ["i64", 3, 32]}]
        self.row["batch"] = {"functions": [{"export": True, "blocks": [{"ops": ops}]}]}
        obs.bounds(self.row, ("get", "proven", "i64"))
        ops.pop()
        with self.assertRaisesRegex(obs.Difference, "slot loads"):
            obs.bounds(self.row, ("get", "proven", "i64"))

    def test_a_shadow_bounds_panic_must_terminate(self):
        self.block["steps"] = [["eval", 1, 42, ["native", ["get", "float", "shadow"]], [0, 2], None]]
        ops = [{"bin": ["ult", 0, 1]}]
        fault = {"ops": [{"call": ["fai_bce_unsound_panic", []]}], "exit": "trap"}
        blocks = [{"ops": ops}, fault, {"ops": [{"load": ["f64", 0, 32]}]}]
        self.row["batch"] = {"functions": [{"export": True, "blocks": blocks}]}
        obs.bounds(self.row, ("get", "shadow", "f64"))
        fault["exit"] = {"return": []}
        with self.assertRaisesRegex(obs.Difference, "terminal index fault"):
            obs.bounds(self.row, ("get", "shadow", "f64"))

    def test_a_signed_upper_bound_alone_does_not_reject_negative_indices(self):
        self.block["steps"] = [["eval", 1, 42, ["native", ["get", "float", "checked"]], [0, 2], None]]
        comparison = {"bin": ["ult", 0, 1]}
        fault = {"ops": [{"call": ["fai_array_index_panic", []]}], "exit": "trap"}
        blocks = [{"ops": [{"readonly": [1, 24]}, comparison]}, fault, {"ops": [{"load": ["f64", 0, 32]}]}]
        self.row["batch"] = {"functions": [{"export": True, "blocks": blocks}]}
        obs.bounds(self.row, ("get", "checked", "f64"))
        comparison["bin"][0] = "lt"
        with self.assertRaisesRegex(obs.Difference, "unsigned index bounds"):
            obs.bounds(self.row, ("get", "checked", "f64"))

    def test_array_store_needs_an_ownership_check(self):
        self.block["steps"] = [["eval", 1, 42, ["native", ["set", "integer", "proven"]], [0, 2, 3], None]]
        ops = [{"store": [1, 0, 32]}]
        self.row["batch"] = {"functions": [{"export": True, "blocks": [{"ops": ops}]}]}
        with self.assertRaisesRegex(obs.Difference, "unique ownership"):
            obs.bounds(self.row, ("set", "proven", "i64"))

    def test_every_call_must_forward_the_recycled_cell(self):
        op = ["call", ["Dict", "balance"]]
        self.block["steps"] = [["eval", 1, 5, op, [2], 0], ["eval", 2, 6, op, [2], 1]]
        case = program("forwards", "insert", "Dict.balance")
        obs.backend(case, self.row)
        self.block["steps"][-1][-1] = None
        with self.assertRaisesRegex(obs.Difference, "forwarded tokens"):
            obs.backend(case, self.row)

    def test_an_absent_call_cannot_forward_storage(self):
        with self.assertRaisesRegex(obs.Difference, "forwarded call"):
            obs.backend(program("forwards", "insert", "Dict.balance"), self.row)

    def test_reuse_signature_requires_the_same_size(self):
        self.entry["signature"]["reuse"] = 5
        obs.backend(program("reuseEntry", "balance", True), self.row)
        with self.assertRaisesRegex(obs.Difference, "reuseSignature"):
            obs.backend(program("reuseSignature", "balance", [4]), self.row)

    def test_missing_cleanup_step(self):
        self.audit[0]["blocks"][0]["steps"].pop()
        with self.assertRaisesRegex(obs.Difference, "steps"):
            obs.verify_ownership("M.f", self.row["definition"], self.audit, None)

    def test_missing_branch_exit(self):
        self.block["exit"] = ["branch", 0, 1, 2]
        with self.assertRaisesRegex(obs.Difference, "paths"):
            obs.verify_ownership("M.f", self.row["definition"], self.audit, None)

    def test_different_field_width_rejected(self):
        self.block["steps"][0][3][-1] = 2
        with self.assertRaisesRegex(ValueError, "mismatched reuse"):
            obs.verify_ownership("M.f", self.row["definition"], self.audit, None)

    def test_relabeling_a_consumer_as_a_borrow_fails(self):
        self.audit[0]["blocks"][0]["steps"][-1]["eval"]["operands"][0][1] = True
        with self.assertRaisesRegex(obs.Difference, "projection"):
            obs.verify_ownership("M.f", self.row["definition"], self.audit, None)

    def test_missing_lifted_function(self):
        self.row["definition"]["lambdas"] = [[2, {**deepcopy(self.entry), "id": 2}]]
        with self.assertRaisesRegex(obs.Difference, "functions"):
            obs.verify_ownership("M.f", self.row["definition"], self.audit, None)

    def test_oracle_must_actually_verify_every_block(self):
        with patch.object(obs, "run_json", return_value={"schemaVersion": 1, "blocks": 0}):
            with self.assertRaisesRegex(obs.Difference, "verified blocks"):
                obs.verify_ownership("M.f", self.row["definition"], self.audit, None)

    def test_signed_bool_is_not_an_integer_answer(self):
        with self.assertRaises(obs.Difference):
            obs.same("result", 0, False)

    def test_multi_register_layouts(self):
        self.assertEqual(obs.lanes(obs.rust_rep({"Spread": ["ScalarFloat", "ScalarFloat"]})),
                          ["f64", "f64"])

    def test_seven_words_and_a_raw_tag(self):
        result = obs.rust_rep({"TaggedResult": [7, 2]})
        self.assertEqual(ownership.owner_width(result), 7)
        self.assertEqual(obs.lanes(result), ["i64"] * 8)
        self.assertEqual(ownership.payload(result, 1), ["fields", 2])

    def test_pair_of_uniform_owners(self):
        result = obs.rust_rep({"Spread": ["Uniform", "Uniform"]})
        self.assertEqual((ownership.owner_width(result), obs.lanes(result)), (2, ["i64", "i64"]))

    def test_result_with_one_intact_arm(self):
        self.assertEqual(ownership.payload(["result", 0, 3], 0), "word")

    def test_an_oversized_result_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "unknown representation"):
            obs.lanes(["result", 8, 0])

    def test_zero_width_does_not_mean_one_split_field(self):
        with self.assertRaisesRegex(ValueError, "unknown representation"):
            obs.lanes(["result", 1, 2])

    def test_a_tag_cannot_change_owner_count(self):
        types = {3: ["result", 2, 3]}
        ownership.group(["unpack", 1], [3], ["fields", 3], types)
        with self.assertRaisesRegex(ValueError, "extracted payload"):
            ownership.group(["unpack", 0], [3], ["fields", 3], types)

    def test_raw_int_does_not_fit_a_uniform_lane(self):
        with self.assertRaisesRegex(ValueError, "uniform slots"):
            ownership.group(["pack"], [0, 1], ["fields", 2], {0: "word", 1: "int"})

    def linked(self):
        block = {"steps": [["eval", 1, 0, ["immediate", 1], [], None],
                           ["eval", 2, 0, ["make", 1], [0, 1], None],
                           ["eval", 3, 0, ["make", 2], [1, 0], None]],
                 "exit": ["link", [[3, 0], [2, 1]], [0]]}
        return block, dict.fromkeys(range(4), "word")

    def test_nested_destinations_are_ordered(self):
        self.assertEqual(ownership.destinations(*self.linked()), [3, 2])

    def test_a_scalar_sibling_can_share_a_recursive_cell(self):
        block, types = self.linked()
        types[4] = "float"
        block["steps"][1][4][0] = 4
        self.assertEqual(ownership.destinations(block, types), [3, 2])

    def test_a_recursive_pointer_cannot_replace_raw_bits(self):
        block, types = self.linked()
        types[1] = "float"
        with self.assertRaisesRegex(ValueError, "recursive field"):
            ownership.destinations(block, types)

    def test_a_raw_float_is_allowed_only_in_the_first_sixty_four_slots(self):
        types = {0: "float", 1: "word"}
        ownership.group(["make", 0], [0] * 64 + [1], "word", types)
        with self.assertRaisesRegex(ValueError, "constructor slots"):
            ownership.group(["make", 0], [0] * 65, "word", types)

    def test_a_record_cannot_store_a_raw_integer_as_an_owner(self):
        with self.assertRaisesRegex(ValueError, "constructor slots"):
            ownership.group(["make", 0], [0], "word", {0: "int"})

    def test_a_raw_result_still_borrows_a_boxed_parent(self):
        ownership.group(["field", 0, 1], [0], "float", {0: "word"})
        with self.assertRaisesRegex(ValueError, "boxed parent"):
            ownership.group(["field", 0, 1], [0], "float", {0: "float"})

    def test_cannot_link_through_an_owned_field(self):
        block, types = self.linked()
        block["exit"][1][0][1] = 1
        with self.assertRaisesRegex(ValueError, "recursive field"):
            ownership.destinations(block, types)

    def test_a_link_cannot_publish_an_alias_first(self):
        block, types = self.linked()
        block["steps"].append(["dup", 2])
        with self.assertRaisesRegex(ValueError, "second owner"):
            ownership.destinations(block, types)

    def test_an_extended_tag_cannot_use_a_compact_offset(self):
        block, types = self.linked()
        block["steps"][1][3][1] = 2048
        with self.assertRaisesRegex(ValueError, "layout"):
            ownership.destinations(block, types)

    def test_duplicate_cell_in_the_same_link(self):
        block, types = self.linked()
        block["exit"][1].append([3, 0])
        with self.assertRaisesRegex(ValueError, "distinct cells"):
            ownership.destinations(block, types)

    def test_unknown_representation(self):
        with self.assertRaisesRegex(ValueError, "unknown"):
            obs.rust_rep({"mystery": "Uniform"})
