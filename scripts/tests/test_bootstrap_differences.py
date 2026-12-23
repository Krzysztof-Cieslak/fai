"""Reject changes that leave a Rust assertion failing for a different reason."""

from copy import deepcopy
import hashlib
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


class UniformHeadTests(unittest.TestCase):
    def setUp(self):
        self.entry = {"signature": {"borrowed": [False, True]}, "parameters": [0, 1], "loans": [1],
                      "projections": [[8, False]], "blocks": [{"steps": [], "exit": ["return", 0]},
                      {"steps": [["eval", 8, 5, ["field", 0, 2], [1], None]], "exit": ["return", 8]}]}
        self.blocks = [{"ops": [{"imm": ["and", 0, 1]}, {"const": ["i64", 0]}, {"imm": ["eq", 1, 0]}],
                        "exit": {"branch": [3, [1, [0]], [2, []]]}},
                       {"params": ["i64"], "ops": [{"load": ["i64", 0, 8]}, {"call": ["fai_dup", [1]]}],
                        "exit": {"return": [2]}}, {"ops": [{"call": ["fai_drop", [0]]}], "exit": "trap"}]

    def test_the_slot_is_both_acquired_and_returned(self):
        differences.uniform_head(self.entry, self.blocks)

    def test_a_second_load_can_be_a_descriptor_lookup(self):
        self.blocks[1]["ops"].insert(1, {"load": ["i64", 1, 8]})
        with self.assertRaisesRegex(Difference, "one compact slot"):
            differences.uniform_head(self.entry, self.blocks)

    def test_the_original_list_cannot_replace_the_acquired_result(self):
        self.blocks[1]["exit"]["return"] = [0]
        with self.assertRaisesRegex(Difference, "acquire"):
            differences.uniform_head(self.entry, self.blocks)

    def test_a_reversed_tag_test_would_load_from_an_immediate(self):
        self.blocks[0]["ops"][2]["imm"][0] = "ne"
        with self.assertRaisesRegex(Difference, "nonempty list guard"):
            differences.uniform_head(self.entry, self.blocks)

    def test_a_borrowed_head_cannot_escape_its_list(self):
        self.entry["loans"].append(8)
        with self.assertRaisesRegex(Difference, "sole list loan"):
            differences.uniform_head(self.entry, self.blocks)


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


class MappedLengthTests(unittest.TestCase):
    def setUp(self):
        def step(result, op, *args):
            return ["eval", result, 10, op, list(args), None]

        self.start = {"label": 0, "steps": [step(4, ["compare", "<"], 0, 1)], "exit": ["branch", 4, 1, 2]}
        self.done = {"label": 2, "steps": [], "exit": ["return", 3]}
        self.items = [step(5, ["native", ["takeSlot", "int", "proven"]], 3, 0),
                      step(6, ["literal", 1]), step(7, ["arithmetic", "+"], 0, 6),
                      step(8, ["arithmetic", "+"], 5, 5),
                      step(9, ["native", ["putSlot", "int", "proven"]], 3, 0, 8)]
        self.body = {"label": 1, "steps": self.items, "exit": ["recur", [7, 1, 2, 9]]}
        self.loop = {"parameters": [0, 1, 2, 3], "blocks": [self.start, self.done, self.body]}

    def test_slot_replacement_preserves_length(self):
        differences.map_loop(self.loop, True)

    def test_builder_reads_the_original_and_appends_to_the_destination(self):
        self.items[0][3:5] = [["native", ["get", "int", "proven"]], [2, 0]]
        self.items[4][3:5] = [["native", ["pushReserved", "int", "proven"]], [3, 8]]
        differences.map_loop(self.loop, False)

    def test_a_wrong_limit_cannot_justify_a_transfer(self):
        self.start["steps"][0][4] = [0, 2]
        with self.assertRaisesRegex(Difference, "iteration limit"):
            differences.map_loop(self.loop, True)

    def test_an_unreachable_restoration_cannot_prove_completion(self):
        self.start["exit"][2:] = [2, 1]
        with self.assertRaisesRegex(Difference, "completed destination"):
            differences.map_loop(self.loop, True)

    def test_the_destination_cannot_be_the_original_source(self):
        self.done["exit"][1] = 2
        with self.assertRaisesRegex(Difference, "completed destination"):
            differences.map_loop(self.loop, True)

    def test_the_same_slot_must_be_restored(self):
        self.items[-1][4][1] = 7
        with self.assertRaisesRegex(Difference, "write mapped element"):
            differences.map_loop(self.loop, True)

    def test_the_value_must_be_doubled(self):
        self.items[3][4] = [5, 6]
        with self.assertRaisesRegex(Difference, "double the element"):
            differences.map_loop(self.loop, True)

    def test_the_limit_must_be_invariant(self):
        self.body["exit"][1][1] = 7
        with self.assertRaisesRegex(Difference, "map back edge"):
            differences.map_loop(self.loop, True)

    def test_the_original_cursor_cannot_be_reused_on_the_back_edge(self):
        self.body["exit"][1][0] = 0
        with self.assertRaisesRegex(Difference, "map back edge"):
            differences.map_loop(self.loop, True)

    def test_the_updated_owner_must_reach_the_next_iteration(self):
        self.body["exit"][1][3] = 3
        with self.assertRaisesRegex(Difference, "map back edge"):
            differences.map_loop(self.loop, True)


class MappedEntryTests(unittest.TestCase):
    def check(self, reuse, *, target=None, stores=None):
        name = "M.double$loop$9"
        symbol = "ff_" + hashlib.sha256(name.encode()).hexdigest() + ("_ii_v_v" if reuse else "_iibv_v")
        signature = {"name": symbol, "params": ["i64"] * (3 if reuse else 4), "returns": ["i64"]}
        caller = {"imports": [signature],
                  "functions": [{"blocks": [{"ops": [{"call": [target or symbol, []]}]}]}]}
        offsets = stores if stores is not None else [32, 32] if reuse else [32, 24]
        writes = [{"store": [0, 2, offset]} for offset in offsets]
        loop = {"functions": [{"signature": signature, "blocks": [{"ops": writes}]}]}
        differences.map_entry(caller, loop, name, reuse)

    def test_a_take_and_restore_both_address_the_element_area(self):
        self.check(True)

    def test_a_builder_advances_the_length_after_writing_the_element(self):
        self.check(False)

    def test_an_unused_import_cannot_prove_the_call(self):
        with self.assertRaisesRegex(Difference, "map loop call"):
            self.check(True, target="ff_different")

    def test_a_slot_transfer_must_not_increment_the_length(self):
        with self.assertRaisesRegex(Difference, "map array writes"):
            self.check(True, stores=[32, 24])

    def test_a_builder_must_extend_its_initialized_prefix(self):
        with self.assertRaisesRegex(Difference, "map array writes"):
            self.check(False, stores=[32])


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
