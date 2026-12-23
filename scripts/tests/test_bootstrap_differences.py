"""Reject changes that leave a Rust assertion failing for a different reason."""

from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_differences as differences
from bootstrap_observations import Difference
import bootstrap_rebuild as rebuild


class FailureSiteTests(unittest.TestCase):
    def setUp(self):
        self.test = "tests::a_nullary_float_initializer_returns_bits_without_a_temporary_box"
        self.source = ('#[test]\nfn a_nullary_float_initializer_returns_bits_without_a_temporary_box() {\n'
                       '    assert_eq!(call_count(&ir), 1);\n'
                       '    assert!(ir.contains("bitcast.f64"), "{ir}");\n}\n')
        self.message = f"thread '{self.test}' (13) panicked at {differences.CODEGEN}:4:5:\n"

    def verify(self):
        return differences.failure_site(self.test, self.message, {differences.CODEGEN: self.source})

    def test_match_the_predicate_within_the_original_test(self):
        self.assertEqual(self.verify(), {"file": differences.CODEGEN, "line": 4, "column": 5,
                                         "predicate": 'assert!(ir.contains("bitcast.f64"),'})

    def test_a_different_check_in_the_same_test_cannot_explain_a_failure(self):
        self.message = self.message.replace(":4:5:", ":3:5:")
        with self.assertRaisesRegex(ValueError, "different Rust predicate"):
            self.verify()

    def test_a_location_outside_the_file_is_rejected(self):
        self.message = self.message.replace(":4:5:", ":0:5:")
        with self.assertRaisesRegex(ValueError, "invalid Rust assertion location"):
            self.verify()

    def test_a_column_inside_the_expression_is_rejected(self):
        self.message = self.message.replace(":4:5:", ":4:13:")
        with self.assertRaisesRegex(ValueError, "different assertion column"):
            self.verify()

    def test_the_same_predicate_in_another_test_is_rejected(self):
        self.source = self.source.replace(self.test.split("::")[-1], "other")
        with self.assertRaisesRegex(ValueError, "different Rust function"):
            self.verify()

    def test_a_different_module_cannot_supply_the_panic(self):
        self.message = self.message.replace(differences.CODEGEN, "other/tests.rs")
        with self.assertRaisesRegex(ValueError, "failure site"):
            self.verify()

    def test_a_second_panic_is_rejected(self):
        self.message += self.message
        with self.assertRaisesRegex(ValueError, "ambiguous Rust failure"):
            self.verify()

    def test_a_different_test_cannot_supply_the_panic(self):
        self.message = self.message.replace(self.test, "another")
        with self.assertRaisesRegex(ValueError, "missing or ambiguous"):
            self.verify()

    def test_a_multiline_predicate_with_the_same_leading_macro_is_checked(self):
        self.test = "tests::generic_local_drops_test_the_immediate_tag_before_calling_runtime"
        self.message = f"thread '{self.test}' (13) panicked at {differences.CODEGEN}:2:5:\n"
        self.source = ('fn generic_local_drops_test_the_immediate_tag_before_calling_runtime() {\n'
                       '    assert_eq!(\n        ir.matches("band_imm").count(),\n        2,\n        "{ir}"\n    );\n}\n')
        self.assertEqual(self.verify()["line"], 2)
        self.source = self.source.replace("band_imm", "atomic_load")
        with self.assertRaisesRegex(ValueError, "different Rust predicate"):
            self.verify()

    def test_a_failed_replay_needs_the_log_for_that_kind_of_assertion(self):
        records = {"fai-codegen": {self.test: {"instructionAssertions": False}}}
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            dest = folder / "replayed-instructions"
            dest.mkdir()
            (dest / "stdout").write_text(self.message)
            sites = differences.failure_sites(folder, records, {differences.CODEGEN: self.source})
            self.assertEqual(sites, {"fai-codegen::" + self.test: {**self.verify(), "kind": "instructionAssertions"}})

    def test_a_passing_predicate_with_a_different_abi_needs_no_panic(self):
        records = {"fai-codegen": {"tagged_division": {"status": "different", "instructionAssertions": True}}}
        self.assertEqual(differences.failure_sites(None, records, {}), {})


class ComparisonTests(unittest.TestCase):
    def setUp(self):
        self.case = {"name": "run", "test": "tests::a_nullary_float_initializer_returns_bits_without_a_temporary_box",
                     "kind": "instructions"}
        self.definition = {"entry": {"signature": {"result": "float"}}, "id": ["M", "run"]}
        self.ops = [{"call": ["pi", []]}]
        self.batch = {"imports": [{"name": "pi", "params": [], "returns": ["f64"]}],
                      "functions": [{"blocks": [{"ops": self.ops}]}]}
        self.row = {"definition": self.definition, "batch": self.batch}
        self.proof = {"batch": rebuild.digest(self.batch), "owned": rebuild.digest(self.definition)}

    def result(self):
        proof = differences.retain(self.case, self.row, self.proof)
        return {"status": "different", "instructionAssertions": False, "observations": [{"evidence": proof}]}

    def test_record_the_native_choice_without_converting_the_rust_failure_to_a_pass(self):
        name = self.case["test"]
        result = self.result()
        before = deepcopy(result)
        counts = differences.reviewed({"fai-codegen": {name: [self.case]}}, {"fai-codegen": {name: result}})
        self.assertEqual(counts, {"float-return": 1})
        self.assertEqual(result, before)

    def test_a_different_code_body_must_match_the_inspection_digest(self):
        self.ops.clear()
        with self.assertRaisesRegex(Difference, "comparison instructions"):
            differences.verify([self.case], self.result())

    def test_a_different_definition_must_match_the_ownership_digest(self):
        self.definition["entry"]["signature"]["result"] = "word"
        with self.assertRaisesRegex(Difference, "comparison ownership"):
            differences.verify([self.case], self.result())

    def test_an_abi_difference_is_distinct_from_an_instruction_spelling(self):
        result = self.result()
        result["observations"][0]["difference"] = {"observation": "ABI"}
        with self.assertRaisesRegex(Difference, "reason for the difference"):
            differences.verify([self.case], result)

    def test_a_passing_rust_predicate_cannot_be_reported_as_a_failed_instruction_check(self):
        result = self.result()
        result["instructionAssertions"] = True
        with self.assertRaisesRegex(Difference, "original IR assertion"):
            differences.verify([self.case], result)

    def test_a_modified_result_layout_cannot_claim_the_float_explanation(self):
        self.batch["imports"][0]["returns"] = ["i64"]
        self.proof["batch"] = rebuild.digest(self.batch)
        with self.assertRaisesRegex(ValueError, "direct unboxed Float"):
            differences.verify([self.case], self.result())

    def test_an_unreviewed_failure_cannot_inherit_a_previous_explanation(self):
        self.case["test"] = "tests::another_float_test"
        with self.assertRaisesRegex(ValueError, "verified code alternative"):
            differences.verify([self.case], self.result())

    def test_one_function_cannot_replace_another(self):
        self.case["name"] = "other"
        with self.assertRaisesRegex(Difference, "compared definition"):
            differences.verify([self.case], self.result())

    def test_an_unrelated_case_does_not_attach_an_unchecked_witness(self):
        self.case["kind"] = "ownership"
        self.assertIs(differences.retain(self.case, self.row, self.proof), self.proof)


class UpdateTests(unittest.TestCase):
    def setUp(self):
        self.blocks = [
            {"ops": [{"bin": ["ult", 0, 3]}], "exit": {"branch": [4, [1, []], [2, []]]}},
            {"params": ["i64", "f64", "i64"], "ops": [{"atomicLoad": 2}, {"imm": ["eq", 3, 1]}],
             "exit": {"branch": [4, [3, []], [4, []]]}},
            {"ops": [{"call": ["fai_array_index_panic", []]}], "exit": "trap"},
            {"params": ["i64", "f64", "i64"], "ops": [{"store": [1, 5, 32]}]},
            {"ops": [{"call": ["fai_box_float", [3]]}, {"call": ["fai_array_set", [2, 7, 4]]}]},
        ]

    def test_float_store_is_typed_by_the_block_parameter(self):
        differences.array_store(self.blocks, False)

    def test_replacing_the_float_store_with_an_index_store_is_rejected(self):
        self.blocks[3]["ops"][0]["store"][0] = 0
        with self.assertRaisesRegex(Difference, "element type"):
            differences.array_store(self.blocks, False)

    def test_an_inverted_ownership_branch_is_rejected(self):
        self.blocks[1]["exit"]["branch"] = [4, [4, []], [3, []]]
        with self.assertRaisesRegex(Difference, "unique array branch"):
            differences.array_store(self.blocks, False)

    def test_the_comparison_result_must_feed_the_guard(self):
        self.blocks[1]["exit"]["branch"][0] = 3
        with self.assertRaisesRegex(Difference, "store condition"):
            differences.array_store(self.blocks, False)

    def test_ownership_check_cannot_replace_the_bounds_check(self):
        self.blocks[0]["exit"]["branch"][1][0] = 3
        with self.assertRaisesRegex(Difference, "bounds before ownership"):
            differences.array_store(self.blocks, False)

    def test_a_trap_without_the_expected_diagnostic_is_rejected(self):
        self.blocks[2]["ops"].clear()
        with self.assertRaisesRegex(Difference, "out-of-bounds diagnostic"):
            differences.array_store(self.blocks, False)


class BorrowTests(unittest.TestCase):
    def setUp(self):
        self.definition = {"entry": {"signature": {"borrowed": [False, True]}, "parameters": [0, 1],
                                     "tree": 1, "cursors": [1, 2, 3], "loans": [1, 2, 3],
                                     "blocks": [{"exit": ["recur", [0, 2]]}, {"exit": ["recur", [0, 3]]}]}}
        self.ops = [{"call": ["fai_data_peek", [1, 2]]}, {"call": ["fai_data_peek", [1, 8]]}]
        self.batch = {"functions": [{"blocks": [{"ops": self.ops}]}]}

    def check(self):
        differences.alternative("borrowed-root", self.definition, self.batch, {})

    def test_the_borrowed_root_and_both_descendants_survive(self):
        self.check()

    def test_one_cursor_used_twice_cannot_account_for_both_branches(self):
        self.definition["entry"]["blocks"][0]["exit"][1][1] = 3
        with self.assertRaisesRegex(ValueError, "borrow both"):
            self.check()

    def test_a_consumed_child_invalidates_the_borrow_explanation(self):
        self.definition["entry"]["loans"].remove(2)
        with self.assertRaisesRegex(ValueError, "borrow both"):
            self.check()

    def test_decrementing_a_borrowed_cursor_invalidates_the_explanation(self):
        self.ops.append({"store": [0, 1, 0]})
        with self.assertRaisesRegex(ValueError, "borrow both"):
            self.check()


class GuardTests(unittest.TestCase):
    def setUp(self):
        def guard(slot):
            return {"params": ["i64", "i64"], "ops": [{"imm": ["and", slot, 1]}, {"imm": ["ne", 2, 0]}],
                    "exit": {"branch": [3, [6, []], [2 + slot, [slot]]]}}

        def header(slot):
            return {"params": ["i64"], "ops": [{"atomicLoad": 0}, {"imm": ["and", 1, 1 << 38]},
                                               {"imm": ["ne", 2, 0]}],
                    "exit": {"branch": [3, [6, []], [4 + slot, [0]]]}}

        def release():
            return {"ops": [{"call": ["fai_drop", [0]]}]}

        self.blocks = [guard(0), guard(1), header(0), header(1), release(), release(), {"ops": []}]

    def test_both_paths_guard_the_header_and_the_runtime_call(self):
        differences.guarded_drops(self.blocks)

    def test_a_non_pointer_must_skip_the_atomic_load(self):
        self.blocks[0]["exit"]["branch"][1][0] = 2
        with self.assertRaisesRegex(Difference, "skip immortal"):
            differences.guarded_drops(self.blocks)

    def test_the_header_check_requires_the_immortal_mask(self):
        self.blocks[2]["ops"][1]["imm"][2] = 1 << 39
        with self.assertRaisesRegex(Difference, "immortal flag"):
            differences.guarded_drops(self.blocks)

    def test_the_runtime_must_drop_the_checked_value(self):
        self.blocks[5]["ops"][0]["call"][1][0] = 1
        with self.assertRaisesRegex(Difference, "generic owner"):
            differences.guarded_drops(self.blocks)
