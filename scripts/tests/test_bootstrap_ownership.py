"""Validate the ownership projection used to compare compiler generations."""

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


class SuspensionTests(unittest.TestCase):
    def setUp(self):
        self.name = ["M", "Later"]
        self.op = ["suspend", self.name, 1, 17]
        self.registers = {0: "word", 1: "word", 2: "word", 3: "int"}
        self.block = {"steps": [["eval", 2, 4, self.op, [0, 1], None]]}
        head = [self.name, 1, 1]
        unit = ["apply", "Unit", []]
        arrow = ["apply", "->", [unit, ["apply", "!", []], unit]]
        scheme = ["apply", "->", [arrow, ["apply", "!", []], ["apply", "M.Delay", []]]]
        self.target = ["constructor", head, [head], scheme, scheme, False, True, "private"]
        self.body = {"id": 17, "captures": [0, 1], "parameters": [2], "blocks": [],
                     "registers": list(self.registers.items()),
                     "signature": {"arguments": ["word"], "result": "word"}}
        self.owned = {"targets": [[self.name, self.target]], "lambdas": [[17, self.body]],
                      "entry": {"blocks": [self.block]}}

    def test_entry_agrees_with_both_captures(self):
        ownership.suspensions(self.owned)
        ownership.group(self.op, [0, 1], "word", self.registers)
        self.assertEqual(ownership.access(self.op, [0, 1], {}), [False, False])

    def test_an_opening_transfers_the_state(self):
        op = ["openSuspension", self.name]
        ownership.group(op, [0], "word", self.registers)
        self.assertEqual(ownership.access(op, [0], {}), [False])

    def test_only_the_callee_can_be_borrowed(self):
        op = ["resume", self.name, True]
        ownership.group(op, [0, 1], "word", self.registers)
        self.assertEqual(ownership.access(op, [0, 1], {}), [True, False])
        self.assertEqual(ownership.access(["resume", self.name, False], [0, 1], {}), [False, False])

    def test_a_nonboolean_loan_is_invalid(self):
        with self.assertRaisesRegex(ValueError, "suspension call"):
            ownership.group(["resume", self.name, 1], [0, 1], "word", self.registers)

    def test_raw_capture_is_invalid(self):
        with self.assertRaisesRegex(ValueError, "uniform slots"):
            ownership.group(self.op, [0, 3], "word", self.registers)

    def test_the_entry_takes_one_compact_slot(self):
        ownership.group(self.op, [0] * 14, "word", self.registers)
        with self.assertRaisesRegex(ValueError, "compact suspension"):
            ownership.group(self.op, [0] * 15, "word", self.registers)

    def test_a_reuse_token_must_include_the_entry(self):
        self.block["steps"][0][-1] = "incoming"
        def apply(width):
            return list(ownership.steps(self.block, self.registers, {0, 1, 2}, {}, {ownership.INCOMING: width}))
        self.assertEqual(apply(3)[0]["eval"]["reuse"], ownership.INCOMING)
        with self.assertRaisesRegex(ValueError, "mismatched reuse"):
            apply(2)

    def test_incomplete_environment_is_invalid(self):
        self.body["captures"].pop()
        with self.assertRaisesRegex(ValueError, "lifted entry"):
            ownership.suspensions(self.owned)

    def test_a_changed_tag_is_invalid(self):
        self.op[2] = 0
        with self.assertRaisesRegex(ValueError, "lifted entry"):
            ownership.suspensions(self.owned)

    def test_an_exported_constructor_cannot_authorize_storage(self):
        self.target[-1] = "public"
        with self.assertRaisesRegex(ValueError, "unproved suspension"):
            ownership.suspensions(self.owned)

    def test_a_declared_variable_does_not_prove_a_unit_input(self):
        self.target[3][2][0][2][0] = ["parameter", 0]
        with self.assertRaisesRegex(ValueError, "unproved suspension"):
            ownership.suspensions(self.owned)

    def test_a_repeated_body_cannot_replace_the_lifted_entry(self):
        self.owned["lambdas"].append([17, self.body])
        with self.assertRaisesRegex(ValueError, "duplicate lifted entry"):
            ownership.suspensions(self.owned)

    def test_a_single_argument_does_not_saturate_a_binary_lambda(self):
        self.body["signature"]["arguments"].append("word")
        with self.assertRaisesRegex(ValueError, "lifted entry"):
            ownership.suspensions(self.owned)


class OwnerPredicateTests(unittest.TestCase):
    def setUp(self):
        self.first = ["eval", 3, 10, ["native", ["slice"]], [0, 1, 2], None]
        self.last = ["eval", 4, 11, ["native", ["sliceOwned"]], [0, 1, 2], None]
        self.registers = {0: "int", 1: "int", 2: "word", 3: "word", 4: "word"}

    def test_an_immediate_load_can_keep_an_ordinary_index_guard(self):
        load = ["native", ["get", ["taggedInt", "proven"], "checked"]]
        ownership.group(load, [2, 0], "int", self.registers)
        self.assertEqual(ownership.access(load, [2, 0], {}), [True, True])
        with self.assertRaisesRegex(ValueError, "tagged integer slot"):
            ownership.group(load, [2, 0], "word", self.registers)

    def test_a_reserved_append_needs_its_own_capacity_proof(self):
        store = ["native", ["pushReserved", ["taggedInt", "shadow"], "shadow"]]
        ownership.group(store, [2, 1], "word", self.registers)
        self.assertEqual(ownership.access(store, [2, 1], {}), [False, False])
        store[1][2] = "checked"
        with self.assertRaisesRegex(ValueError, "tagged integer slot"):
            ownership.group(store, [2, 1], "word", self.registers)

    def test_an_immediate_overwrite_still_consumes_its_array(self):
        store = ["native", ["set", ["taggedInt", "proven"], "checked"]]
        ownership.group(store, [2, 0, 1], "word", self.registers)
        self.assertEqual(ownership.access(store, [2, 0, 1], {}), [False, False, False])
        with self.assertRaisesRegex(ValueError, "tagged integer slot"):
            ownership.group(store, [2, 0, 3], "word", self.registers)

    def test_array_comparisons_borrow_the_needle_and_the_buffer(self):
        op = ["native", ["equalAt", True, "checked"]]
        fast = ["native", ["equalIntAt", True, "checked", "shadow"]]
        args = [2, 0, 3]
        ownership.group(op, args, "word", self.registers)
        ownership.group(fast, args, "word", self.registers)
        self.assertEqual(ownership.access(op, args, {}), [True] * 3)
        self.assertEqual(ownership.access(fast, args, {}), [True] * 3)
        with self.assertRaisesRegex(ValueError, "array comparison"):
            ownership.group(fast, [2, 0, 1], "word", self.registers)

    def test_borrowed_application_transfers_every_argument(self):
        inputs = [2, 3, 4]
        ownership.group(["applyBorrowed"], inputs, "word", self.registers)
        self.assertEqual(ownership.access(["applyBorrowed"], inputs, {}), [True, False, False])
        self.assertEqual(ownership.access(["apply"], inputs, {}), [False, False, False])

    def test_borrowed_application_cannot_receive_a_raw_argument(self):
        with self.assertRaisesRegex(ValueError, "uniform callee"):
            ownership.group(["applyBorrowed"], [2, 1], "word", self.registers)

    def test_borrowed_application_cannot_produce_a_raw_result(self):
        with self.assertRaisesRegex(ValueError, "uniform callee"):
            ownership.group(["applyBorrowed"], [2, 3], "int", self.registers)

    def test_slice_ownership_changes_only_the_buffer_loan(self):
        for_op = ownership.access(self.first[3], self.first[4], {})
        self.assertEqual(for_op, [False, False, True])
        self.assertEqual(ownership.access(self.last[3], self.last[4], {}), [False] * 3)

    def test_invalid_slice_bound_layout(self):
        with self.assertRaisesRegex(ValueError, "raw bounds"):
            ownership.group(self.last[3], [2, 1, 0], "word", self.registers)

    def test_utf8_slice_accepts_a_borrowed_buffer_and_returns_a_pointer_option(self):
        op = ["native", ["textSlice"]]
        ownership.group(op, [0, 1, 2], "pointerOption", self.registers)
        self.assertEqual(ownership.access(op, [0, 1, 2], {}), [False, False, True])

    def test_utf8_slice_last_use_must_consume_the_buffer(self):
        op = ["native", ["textSliceOwned"]]
        ownership.group(op, [0, 1, 2], "pointerOption", self.registers)
        self.assertEqual(ownership.access(op, [0, 1, 2], {}), [False] * 3)
        with self.assertRaisesRegex(ValueError, "pointer option"):
            ownership.group(op, [0, 1, 2], "word", self.registers)

    def test_native_result_has_one_owner_and_a_separate_tag(self):
        op = ["native", ["regexSliceParts"]]
        ownership.group(op, [2, 3, 4], "result", self.registers)
        self.assertEqual(ownership.access(op, [2, 3, 4], {}), [True, False, False])
        with self.assertRaisesRegex(ValueError, "owned payload"):
            ownership.group(op, [2, 3, 4], "word", self.registers)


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


class TraversalTests(unittest.TestCase):
    def setUp(self):
        self.fn = {"traversal": ["map", 1, 2, [[1, 2, [0, 1], None]]], "parameters": [0], "loans": []}
        self.types = {i: "int" if i in (15, 16, 18, 36, 37) else "word" for i in range(39)}
        self.blocks = {
            0: {"steps": [["eval", 1, 0, ["immediate", 1], [], None]], "exit": ["jump", 1, [0, 1]]},
            1: {"params": [2, 3], "inherited": [], "steps": [
                ["eval", 36, 0, ["tag", ["mixed"]], [2], None],
                ["eval", 37, 0, ["literal", 1], [], None],
                ["eval", 38, 0, ["compare", "="], [37, 36], None]], "exit": ["branch", 38, 11, 7]},
            7: {"steps": [], "exit": ["jump", 2, [2, 3]]},
            11: {"steps": [
                ["eval", 4, 0, ["field", 0, 2], [2], None],
                ["eval", 5, 0, ["field", 1, 2], [2], None],
                ["eval", 6, 0, ["make", 1], [3, 5], 2]], "exit": ["jump", 1, [4, 6]]},
            2: {"params": [7, 8], "inherited": [], "steps": [
                ["eval", 15, 0, ["tag", ["mixed"]], [8], None],
                ["eval", 16, 0, ["literal", 0], [], None],
                ["eval", 17, 0, ["compare", "="], [16, 15], None]],
                "exit": ["branch", 17, 4, 5]},
            4: {"steps": [], "exit": ["return", 7]},
            5: {"steps": [["eval", 18, 0, ["literal", 1], [], None],
                          ["eval", 19, 0, ["compare", "="], [18, 15], None]],
                "exit": ["branch", 19, 6, 3]},
            6: {"steps": [
                ["eval", 9, 0, ["field", 0, 2], [8], None],
                ["eval", 10, 0, ["field", 1, 2], [8], None],
                ["eval", 11, 0, ["make", 2], [7, 9], 8]], "exit": ["jump", 1, [10, 11]]},
            3: {"steps": [["eval", 14, 0, ["field", 0, 2], [8], None],
                          ["eval", 12, 0, ["field", 1, 2], [8], None],
                          ["eval", 13, 0, ["make", 1], [14, 7], 8]], "exit": ["jump", 2, [13, 12]]},
        }

    def test_each_context_transfers_its_parent(self):
        ownership.traversal(self.fn, self.types, self.blocks)

    def test_a_saved_child_cannot_replace_the_parent(self):
        self.blocks[6]["steps"][-1][4][1] = 10
        with self.assertRaisesRegex(ValueError, "continuation link"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_the_two_child_slots_must_differ(self):
        self.fn["traversal"][3][0][2][-1] = 0
        with self.assertRaisesRegex(ValueError, "traversal slots"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_a_return_cannot_use_the_completed_child_as_its_parent(self):
        self.blocks[3]["exit"][2][1] = 13
        with self.assertRaisesRegex(ValueError, "context return"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_never_accept_a_duplicate_read_of_a_pending_child(self):
        self.blocks[11]["steps"].insert(1, ["eval", 39, 0, ["field", 1, 2], [2], None])
        with self.assertRaisesRegex(ValueError, "pending child"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_a_repeated_parent_is_not_owned(self):
        self.blocks[11]["steps"].insert(0, ["dup", 3])
        with self.assertRaisesRegex(ValueError, "duplicated context"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_a_missing_third_transition_is_rejected(self):
        self.fn["traversal"][3].append([2, 1, [0], None])
        with self.assertRaisesRegex(ValueError, "missing traversal state"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_outer_link_needs_its_own_field(self):
        self.fn["traversal"][3][0][3] = [1, 2, 2]
        with self.assertRaisesRegex(ValueError, "outer cell"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_only_the_empty_link_can_finish_a_map(self):
        self.blocks[2]["exit"][2:] = [5, 4]
        with self.assertRaisesRegex(ValueError, "map result"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_swapped_map_handlers_have_the_wrong_slots(self):
        self.blocks[5]["exit"][2:] = [3, 6]
        with self.assertRaisesRegex(ValueError, "map handler"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_extra_edge_into_a_map_handler(self):
        self.blocks[12] = {"steps": [], "exit": ["jump", 6, []]}
        with self.assertRaisesRegex(ValueError, "unguarded map"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def with_callback(self):
        self.fn["parameters"].insert(0, 20)
        self.types.update({i: "int" for i in range(23, 31)})
        self.blocks[1]["params"] = [21, 2, 3, 23]
        self.blocks[2]["params"] = [22, 7, 8, 24]
        self.blocks[0]["steps"].append(["eval", 25, 0, ["literal", 0], [], None])
        self.blocks[0]["exit"] = ["jump", 1, [20, 0, 1, 25]]
        self.blocks[11]["steps"].extend([["eval", 26, 0, ["literal", 1], [], None],
                                         ["eval", 27, 0, ["arithmetic", "+"], [23, 26], None]])
        self.blocks[11]["exit"] = ["jump", 1, [21, 4, 6, 27]]
        self.blocks[6]["steps"].extend([["eval", 28, 0, ["literal", -1], [], None],
                                        ["eval", 29, 0, ["arithmetic", "+"], [24, 28], None]])
        self.blocks[6]["exit"] = ["jump", 1, [22, 10, 11, 29]]
        self.blocks[3]["exit"] = ["jump", 2, [22, 13, 12, 24]]
        self.blocks[7] = {"steps": [["eval", 30, 0, ["literal", 0], [], None],
                                    ["eval", 31, 0, ["compare", "="], [30, 23], None]],
                          "exit": ["branch", 31, 8, 9]}
        self.blocks[8] = {"steps": [["eval", 32, 0, ["immediate", 1], [], None]],
                          "exit": ["jump", 10, [32]]}
        self.blocks[9] = {"steps": [["dup", 21]], "exit": ["jump", 10, [21]]}
        self.blocks[10] = {"params": [33], "steps": [["eval", 34, 0, ["field", 0, 1], [2], None],
                                                     ["eval", 35, 0, ["apply"], [21, 34], None]],
                           "exit": ["jump", 2, [33, 35, 3, 23]]}

    def test_map_counts_pending_siblings(self):
        self.with_callback()
        ownership.traversal(self.fn, self.types, self.blocks)

    def test_map_starts_without_pending_calls(self):
        self.with_callback()
        self.blocks[0]["steps"][-1][3][1] = 1
        with self.assertRaisesRegex(ValueError, "initial map"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_map_cannot_forget_a_pending_sibling(self):
        self.with_callback()
        self.blocks[11]["steps"][-2][3][1] = 0
        with self.assertRaisesRegex(ValueError, "map push"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_map_cannot_skip_a_decrement(self):
        self.with_callback()
        self.blocks[6]["exit"][2][-1] = 24
        with self.assertRaisesRegex(ValueError, "map descent"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_map_cannot_hand_off_unit_early(self):
        self.with_callback()
        self.blocks[7]["exit"][2:] = [9, 8]
        with self.assertRaisesRegex(ValueError, "map callback"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_map_cannot_substitute_the_result_for_the_callback(self):
        self.with_callback()
        self.blocks[10]["exit"][2][:2] = [35, 33]
        with self.assertRaisesRegex(ValueError, "map callback"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def postorder(self):
        self.with_callback()
        self.fn["traversal"][3][0][1] = 3
        self.types.update({i: "int" if i in (42, 43, 44) else "word" for i in range(39, 49)})
        for block, slot, source in ((11, 39, 2), (6, 40, 8), (3, 41, 8)):
            steps = self.blocks[block]["steps"]
            steps[0][3][2] = steps[1][3][2] = 3
            steps[2][4].append(slot)
            steps.insert(2, ["eval", slot, 0, ["field", 2, 3], [source], None])
        self.blocks[11]["steps"][-2][3][1] = 2
        body = self.blocks[3]["steps"]
        body[-1][4][-1] = 48
        body.insert(-1, ["eval", 48, 0, ["apply"], [22, 41], None])
        self.blocks[3] = {"steps": [["eval", 42, 0, ["literal", -1], [], None],
                                    ["eval", 43, 0, ["arithmetic", "+"], [24, 42], None],
                                    ["eval", 44, 0, ["literal", 0], [], None],
                                    ["eval", 45, 0, ["compare", "="], [44, 43], None]],
                          "exit": ["branch", 45, 12, 13]}
        self.blocks[12] = {"steps": [["eval", 46, 0, ["immediate", 1], [], None]],
                           "exit": ["jump", 14, [46]]}
        self.blocks[13] = {"steps": [["dup", 22]], "exit": ["jump", 14, [22]]}
        self.blocks[14] = {"params": [47], "steps": body, "exit": ["jump", 2, [47, 13, 12, 43]]}

    def test_postorder_handoff(self):
        self.postorder()
        ownership.traversal(self.fn, self.types, self.blocks)

    def test_an_extra_postorder_call_keeps_the_callback_alive(self):
        self.postorder()
        self.blocks[11]["steps"][-2][3][1] = 1
        with self.assertRaisesRegex(ValueError, "map push"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_postorder_zero_test_observes_the_decrement(self):
        self.postorder()
        self.blocks[3]["steps"][-1][4][-1] = 24
        with self.assertRaisesRegex(ValueError, "map callback"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_postorder_consumes_one_group(self):
        self.postorder()
        self.blocks[3]["steps"][0][3][1] = -2
        with self.assertRaisesRegex(ValueError, "map completion"):
            ownership.traversal(self.fn, self.types, self.blocks)


class ReturnTraversalTests(unittest.TestCase):
    def setUp(self):
        self.points = [
            {"push": 9, "resume": 5, "target": 1, "child": 17, "needsCallback": False,
             "cells": [[1, 2]], "saved": [[18, 21]]},
            {"push": 5, "resume": 6, "target": 1, "child": 21, "needsCallback": False,
             "cells": [[4, 2]], "saved": [[3, 26]]},
        ]
        self.fn = {
            "parameters": [0], "loans": [], "signature": {"arguments": ["word"], "result": "int"},
            "compactFields": [[i, "uniform"] for i in (17, 18, 20, 21, 24)],
            "traversal": ["return", 1, 2, {"callback": False, "entries": [1], "points": self.points}],
        }
        self.types = {i: "word" for i in range(28)}
        self.types.update({i: "int" for i in (3, 6, 7, 9, 11, 12, 14, 26, 27)})
        self.types.update({22: "float", 25: "float"})

        def block(exit, *steps, params=()):
            return {"exit": exit, "params": list(params), "inherited": [],
                    "steps": [["eval", reg, 0, op, operands, None] for reg, op, operands in steps]}

        self.blocks = {
            0: block(["jump", 1, [0, 5]], (5, ["immediate", 1], []), params=[0]),
            2: block(["branch", 8, 3, 4], (6, ["tag", ["mixed"]], [4]),
                     (7, ["literal", 0], []), (8, ["compare", "="], [7, 6]), params=[3, 4]),
            3: block(["return", 3]),
            4: block(["branch", 10, 5, 6], (9, ["literal", 1], []), (10, ["compare", "="], [9, 6])),
            1: block(["branch", 13, 7, 9], (11, ["tag", ["mixed"]], [1]),
                     (12, ["literal", 0], []), (13, ["compare", "="], [12, 11]), params=[1, 2]),
            7: block(["jump", 2, [14, 2]], (14, ["literal", 1], [])),
            9: block(["jump", 1, [17, 19]], (17, ["field", 0, 2], [1]),
                     (18, ["field", 1, 2], [1]), (19, ["make", 1], [2, 18])),
            5: block(["jump", 1, [21, 23]], (20, ["field", 0, 2], [4]),
                     (21, ["field", 1, 2], [4]), (22, ["native", ["fromBits"]], [3]),
                     (23, ["make", 2], [20, 22])),
            6: block(["jump", 2, [27, 24]], (24, ["field", 0, 2], [4]),
                     (25, ["field", 1, 2], [4]), (26, ["native", ["toBits"]], [25]),
                     (27, ["arithmetic", "-"], [26, 3])),
        }

    def verify(self):
        ownership.traversal(self.fn, self.types, self.blocks)

    def test_pending_input_and_full_width_result(self):
        self.verify()

    def additive(self):
        plan = self.fn["traversal"][3]
        plan.update(summing=True, tails=[[4, 1, 21]])
        self.points.pop()
        self.points[0]["resume"] = 4
        self.types.update({28: "int", 29: "int", 30: "int", 31: "int", 32: "int"})
        self.blocks[0]["steps"].append(["eval", 28, 0, ["literal", 0], [], None])
        self.blocks[0]["exit"][2].insert(0, 28)
        self.blocks[1]["params"].insert(0, 29)
        self.blocks[7]["steps"].append(["eval", 30, 0, ["arithmetic", "+"], [29, 14], None])
        self.blocks[7]["exit"][2][0] = 30
        self.blocks[9]["exit"][2].insert(0, 29)
        self.blocks[4]["steps"] = self.blocks[5]["steps"][:2] + [
            ["eval", 31, 0, ["literal", 1], [], None],
            ["eval", 32, 0, ["arithmetic", "+"], [31, 3], None],
        ]
        self.blocks[4]["exit"] = ["jump", 1, [32, 21, 20]]
        del self.blocks[5], self.blocks[6]
        # With one return point the dispatch falls through to the handler,
        # emitted directly after the block that supplies its saved child.
        self.blocks[4] = self.blocks.pop(4)

    def test_additive_right_child_inherits_the_total(self):
        self.additive()
        self.verify()

    def test_running_total_starts_at_zero(self):
        self.additive()
        self.blocks[0]["steps"][-1][3][1] = 1
        with self.assertRaisesRegex(ValueError, "initial sum"):
            self.verify()

    def test_first_child_cannot_reset_the_total(self):
        self.additive()
        self.blocks[9]["exit"][2][0] = 28
        with self.assertRaisesRegex(ValueError, "changed incoming total"):
            self.verify()

    def test_leaf_cannot_lose_the_total(self):
        self.additive()
        self.blocks[7]["exit"][2][0] = 14
        with self.assertRaisesRegex(ValueError, "leaf contribution"):
            self.verify()

    def test_a_partial_sum_must_reach_the_next_child(self):
        self.additive()
        self.blocks[4]["exit"][2][0] = 3
        with self.assertRaisesRegex(ValueError, "lost partial sum"):
            self.verify()

    def test_a_doubled_total_is_not_an_independent_contribution(self):
        self.additive()
        self.blocks[4]["steps"][-1][4][0] = 3
        with self.assertRaisesRegex(ValueError, "nonlinear return sum"):
            self.verify()

    def test_floating_total_cannot_reassociate(self):
        self.additive()
        self.fn["signature"]["result"] = "float"
        with self.assertRaisesRegex(ValueError, "invalid additive return"):
            self.verify()

    def test_missing_second_handler(self):
        self.points.pop()
        with self.assertRaisesRegex(ValueError, "misdirected return point"):
            self.verify()

    def test_swapped_branches(self):
        self.blocks[4]["exit"][2:] = [6, 5]
        with self.assertRaisesRegex(ValueError, "misdirected return point"):
            self.verify()

    def test_branch_into_a_handler(self):
        self.blocks[7]["exit"] = ["jump", 6, []]
        with self.assertRaisesRegex(ValueError, "unguarded return dispatch"):
            self.verify()

    def test_changed_width(self):
        self.points[1]["cells"][0][1] = 3
        with self.assertRaisesRegex(ValueError, "invalid private constructor"):
            self.verify()

    def test_missing_second_bitcast(self):
        self.blocks[6]["steps"][2][3] = ["native", ["toInt"]]
        with self.assertRaisesRegex(ValueError, "invalid saved integer"):
            self.verify()

    def test_missing_first_bitcast(self):
        self.blocks[5]["steps"][2][3] = ["native", ["toFloat"]]
        with self.assertRaisesRegex(ValueError, "invalid saved integer"):
            self.verify()

    def test_link_cannot_become_a_pending_child(self):
        self.points[1]["child"] = 20
        self.blocks[5]["exit"][2][0] = 20
        with self.assertRaisesRegex(ValueError, "invalid return arguments"):
            self.verify()

    def test_input_cannot_become_the_parent_link(self):
        self.blocks[9]["steps"][-1][4][0] = 17
        with self.assertRaisesRegex(ValueError, "wrong saved return link"):
            self.verify()

    def test_result_cannot_skip_a_parent(self):
        self.blocks[6]["exit"][2][1] = 4
        with self.assertRaisesRegex(ValueError, "wrong enclosing return link"):
            self.verify()

    def test_integer_payload_cannot_be_scanned_as_an_owner(self):
        self.types[25] = "word"
        with self.assertRaisesRegex(ValueError, "invalid return load"):
            self.verify()

    def test_private_link_cannot_escape(self):
        self.blocks[5]["steps"].append(["eval", 31, 0, ["call", ["M", "g"]], [20], None])
        with self.assertRaisesRegex(ValueError, "private return link escaped"):
            self.verify()

    def test_unverified_restore(self):
        self.points[0]["saved"] = []
        with self.assertRaisesRegex(ValueError, "invalid return padding"):
            self.verify()

    def test_copied_child_does_not_prove_unique_descent(self):
        self.blocks[9]["steps"].append(["dup", 18])
        with self.assertRaisesRegex(ValueError, "invalid pending child"):
            self.verify()

    def test_unknown_input_layout(self):
        self.fn["compactFields"].pop(0)
        with self.assertRaisesRegex(ValueError, "invalid pending child"):
            self.verify()

    def test_repeated_register_cannot_forge_a_private_load(self):
        self.blocks[7]["steps"].append(["eval", 25, 0, ["field", 1, 2], [4], None])
        with self.assertRaisesRegex(ValueError, "repeated return register"):
            self.verify()

    def sibling(self):
        plan = self.fn["traversal"][3]
        plan["entries"].append(10)
        plan["tails"] = [[10, 1, 30]]
        self.points[0]["target"] = 10
        self.blocks[9]["exit"][1] = 10
        self.types.update({28: "word", 29: "word", 30: "word"})
        self.fn["compactFields"].append([30, "uniform"])
        self.blocks[10] = {"params": [28, 29], "inherited": [],
                           "steps": [["eval", 30, 0, ["field", 0, 1], [28], None]],
                           "exit": ["jump", 1, [30, 29]]}

    def test_sibling_tail_inherits_the_link(self):
        self.sibling()
        self.verify()

    def test_same_word_layout_cannot_redirect_a_sibling(self):
        self.sibling()
        self.blocks[10]["exit"][1] = 10
        with self.assertRaisesRegex(ValueError, "wrong return tail destination"):
            self.verify()

    def test_tail_edge_cannot_become_a_second_push(self):
        self.sibling()
        self.blocks[10]["exit"][2][1] = 28
        with self.assertRaisesRegex(ValueError, "tail transfer changed the parent"):
            self.verify()

    def test_removed_tail_case_cannot_leave_a_transfer_certificate(self):
        self.sibling()
        self.blocks[10]["exit"] = ["trap"]
        with self.assertRaisesRegex(ValueError, "unused return tail"):
            self.verify()

    def invariant(self, cursors):
        self.fn.update(parameters=[40, 0], loans=list(cursors), cursors=list(cursors))
        self.fn["signature"]["arguments"].insert(0, "word")
        for label, reg in ((0, 40), (1, 41), (2, 42)):
            self.types[reg] = "word"
            self.blocks[label]["params"].insert(0, reg)
        for label, reg in ((0, 40), (9, 41), (7, 41), (5, 42), (6, 42)):
            self.blocks[label]["exit"][2].insert(0, reg)
        self.verify()
        return ownership.cursor_aliases(self.fn, self.types, self.blocks, {40})

    def test_invariant_loan(self):
        self.assertEqual(self.invariant([40, 41, 42]), {40, 41, 42})

    def test_missing_resume_loan(self):
        with self.assertRaisesRegex(ValueError, "invalid invariant return loans"):
            self.invariant([40, 41])

    def test_input_cannot_borrow_an_invariant_slot(self):
        with self.assertRaisesRegex(ValueError, "invalid invariant return loans"):
            self.invariant([0, 40, 41, 42])


class ReturnCallbackTests(unittest.TestCase):
    """The suspended unary call has one link and invokes its callback on return."""

    def setUp(self):
        self.point = {"push": 7, "resume": 4, "target": 1, "child": 16,
                      "cells": [[4, 1]], "saved": [], "needsCallback": True}
        self.fn = {
            "parameters": [0, 1], "loans": [], "signature": {"arguments": ["word", "word"], "result": "word"},
            "compactFields": [[16, "uniform"], [20, "uniform"]],
            "traversal": ["return", 1, 2, {"callback": True, "entries": [1], "points": [self.point]}],
        }
        self.types = {i: "word" for i in range(36)}
        self.types.update({i: "int" for i in (3, 7, 11, 12, 13, 18, 19, 21, 22, 23, 28)})

        def block(exit, *steps, params=()):
            return {"exit": exit, "params": list(params), "inherited": [],
                    "steps": [["eval", reg, 0, op, operands, None] for reg, op, operands in steps]}

        self.blocks = {
            0: block(["jump", 1, [0, 11, 1, 10]], (10, ["immediate", 1], []),
                     (11, ["literal", 0], []), params=[0, 1]),
            2: block(["branch", 14, 3, 4], (12, ["tag", ["mixed"]], [9]),
                     (13, ["literal", 0], []), (14, ["compare", "="], [13, 12]), params=[6, 7, 8, 9]),
            3: block(["return", 8]),
            1: block(["branch", 15, 7, 8], (15, ["immediate", 3], []), params=[2, 3, 4, 5]),
            7: block(["jump", 1, [2, 19, 16, 17]], (16, ["field", 0, 1], [4]), (17, ["make", 1], [5]),
                     (18, ["literal", 1], []), (19, ["arithmetic", "+"], [3, 18])),
            4: block(["branch", 24, 11, 12], (20, ["field", 0, 1], [9]), (21, ["literal", -1], []),
                     (22, ["arithmetic", "+"], [7, 21]), (23, ["literal", 0], []),
                     (24, ["compare", "="], [23, 22])),
            11: block(["jump", 13, [25]], (25, ["immediate", 1], [])),
            12: block(["jump", 13, [6]]),
            13: block(["jump", 2, [26, 22, 27, 20]], (27, ["apply"], [6, 8]), params=[26]),
            8: block(["branch", 29, 14, 15], (28, ["literal", 0], []), (29, ["compare", "="], [28, 3])),
            14: block(["jump", 16, [30]], (30, ["immediate", 1], [])),
            15: block(["jump", 16, [2]]),
            16: block(["jump", 2, [31, 3, 4, 5]], params=[31]),
        }

    def verify(self):
        ownership.traversal(self.fn, self.types, self.blocks)

    def test_verified_postorder_application(self):
        self.verify()

    def conditional(self):
        self.point.update(cells=[[4, 2]], saved=[[32, 33]])
        self.fn["compactFields"].extend([[32, "uniform"], [33, "uniform"]])
        self.fn["traversal"][3]["tails"] = [[18, 1, 33]]
        self.types.update({34: "int", 35: "int", 36: "word"})
        push = self.blocks[7]["steps"]
        push[0][3][2] = 2
        push[1][4].append(32)
        push.insert(1, ["eval", 32, 0, ["field", 1, 2], [4], None])
        skip = self.blocks[4]
        skip["steps"] = skip["steps"][1:]
        take = {"params": [], "inherited": [], "steps": [
            ["eval", 34, 0, ["literal", -1], [], None],
            ["eval", 35, 0, ["arithmetic", "+"], [7, 34], None],
        ], "exit": ["jump", 1, [6, 35, 33, 20]]}
        self.blocks[4] = {"params": [], "inherited": [], "steps": [
            ["eval", 20, 0, ["field", 0, 2], [9], None],
            ["eval", 33, 0, ["field", 1, 2], [9], None],
        ], "exit": ["branch", 8, 17, 18]}
        self.blocks[13]["steps"] = [["eval", 27, 0, ["immediate", 3], [], None]]
        self.blocks[16]["steps"] = [["eval", 36, 0, ["apply"], [2, 4], None]]
        self.blocks[16]["exit"][2][2] = 36
        self.blocks = {i: b for i, b in self.blocks.items() if i in (0, 2, 3, 1, 7, 4)} | {
            17: skip, 18: take,
        } | {i: b for i, b in self.blocks.items() if i not in (0, 2, 3, 1, 7, 4)}

    def test_a_sibling_can_be_skipped_after_the_first_result(self):
        self.conditional()
        self.verify()

    def test_a_skipped_sibling_needs_a_resource_free_physical_type(self):
        self.conditional()
        tree = app("M.Tree")
        predicate = app("->", app("Int"), app("!"), app("Bool"))
        signature = app("->", predicate, app("!"), app("->", tree, app("!"), app("Bool")))
        view = {"signature": [2, signature, None, None], "plain": [], "boxed": ["M.Tree"]}
        self.fn.update(registers=list(self.types.items()), counts=[[0, "header"], [1, "boxed"]],
                       blocks=[dict(b, label=i) for i, b in self.blocks.items()])
        with self.assertRaisesRegex(ValueError, "resource-free physical input"):
            ownership.check_parameters(view, self.fn)
        view["plain"].append(tree)
        ownership.check_parameters(view, self.fn)

    def test_skipping_a_sibling_must_discharge_its_demand(self):
        self.conditional()
        self.blocks[17]["steps"][0][3][1] = 0
        with self.assertRaisesRegex(ValueError, "wrong return callback count"):
            self.verify()

    def test_visiting_a_sibling_must_discharge_its_demand(self):
        self.conditional()
        self.blocks[18]["steps"][0][3][1] = -2
        with self.assertRaisesRegex(ValueError, "wrong return callback count"):
            self.verify()

    def test_a_tail_cannot_take_the_first_result_as_its_sibling(self):
        self.conditional()
        self.blocks[18]["exit"][2][2] = 8
        self.fn["traversal"][3]["tails"][0][2] = 8
        with self.assertRaisesRegex(ValueError, "invalid conditional return"):
            self.verify()

    def test_a_choice_cannot_switch_on_the_pending_sibling(self):
        self.conditional()
        self.blocks[4]["exit"][1] = 33
        with self.assertRaisesRegex(ValueError, "invalid conditional return"):
            self.verify()

    def test_a_second_parent_cannot_enter_the_sibling(self):
        self.conditional()
        self.blocks[19] = {"params": [], "steps": [], "exit": ["jump", 18, []]}
        with self.assertRaisesRegex(ValueError, "invalid conditional return"):
            self.verify()

    def test_a_resumed_sibling_cannot_acquire_an_extra_owner(self):
        self.conditional()
        self.blocks[4]["steps"].append(["dup", 33])
        with self.assertRaisesRegex(ValueError, "duplicated pending child"):
            self.verify()

    def test_initial_demand(self):
        self.blocks[0]["steps"][1][3][1] = 1
        with self.assertRaisesRegex(ValueError, "invalid initial callback count"):
            self.verify()

    def test_changed_demand_bit(self):
        self.point["needsCallback"] = False
        self.blocks[7]["exit"][2][1] = 3
        with self.assertRaisesRegex(ValueError, "wrong pending callback demand"):
            self.verify()

    def test_missing_first_owner(self):
        self.blocks[7]["exit"][2][1] = 3
        with self.assertRaisesRegex(ValueError, "wrong return callback count"):
            self.verify()

    def test_wrong_decrement(self):
        self.blocks[4]["steps"][1][3][1] = -2
        with self.assertRaisesRegex(ValueError, "wrong return callback count"):
            self.verify()

    def test_early_terminal_use(self):
        self.blocks[4]["exit"][2:] = [12, 11]
        with self.assertRaisesRegex(ValueError, "invalid return callback handoff"):
            self.verify()

    def test_callback_used_as_its_own_operand(self):
        self.blocks[13]["steps"][0][4][1] = 6
        with self.assertRaisesRegex(ValueError, "wrong return callee"):
            self.verify()

    def test_cannot_apply_the_optional_carry(self):
        self.blocks[13]["steps"][0][4][0] = 26
        with self.assertRaisesRegex(ValueError, "wrong return callee"):
            self.verify()

    def test_final_application_must_consume_its_owner(self):
        self.blocks[13]["steps"][0][3][0] = "applyBorrowed"
        self.blocks[13]["steps"].append(["drop", 6])
        with self.assertRaisesRegex(ValueError, "last callback must consume"):
            self.verify()


class FoldTraversalTests(unittest.TestCase):
    def setUp(self):
        self.fn = {"traversal": ["fold", 1, 2, [[1, 3, [0, 2], None]]],
                   "parameters": [0, 1, 2], "loans": []}
        raw = {7, 11, 13, 18, 19, 20, 21, 25, 26}
        self.types = {i: "int" if i in raw else "word" for i in range(27)}
        self.blocks = {
            0: {"steps": [["eval", 12, 0, ["immediate", 1], [], None],
                          ["eval", 13, 0, ["literal", 0], [], None]],
                "exit": ["jump", 1, [0, 1, 2, 12, 13]]},
            1: {"params": [3, 4, 5, 6, 7], "inherited": [], "steps": [
                ["eval", 14, 0, ["field", 0, 3], [5], None],
                ["eval", 15, 0, ["field", 2, 3], [5], None],
                ["reset", 5],
                ["eval", 16, 0, ["immediate", 1], [], None],
                ["eval", 17, 0, ["make", 1], [6, 16, 15], 5],
                ["eval", 18, 0, ["literal", 1], [], None],
                ["eval", 19, 0, ["arithmetic", "+"], [7, 18], None]],
                "exit": ["jump", 1, [3, 4, 14, 17, 19]]},
            2: {"params": [8, 9, 10, 11], "inherited": [], "steps": [
                ["eval", 20, 0, ["tag", ["mixed"]], [10], None],
                ["eval", 21, 0, ["literal", 0], [], None],
                ["eval", 22, 0, ["compare", "="], [21, 20], None]],
                "exit": ["branch", 22, 3, 4]},
            3: {"steps": [], "exit": ["return", 9]},
            4: {"steps": [["eval", 23, 0, ["field", 0, 3], [10], None],
                          ["eval", 24, 0, ["field", 2, 3], [10], None],
                          ["drop", 10],
                          ["eval", 25, 0, ["literal", -1], [], None],
                          ["eval", 26, 0, ["arithmetic", "+"], [11, 25], None]],
                "exit": ["jump", 1, [8, 9, 24, 23, 26]]},
        }

    def test_ignore_only_verified_padding(self):
        ownership.traversal(self.fn, self.types, self.blocks)

    def test_reject_a_live_field_in_the_padding_slot(self):
        self.blocks[1]["steps"][4][4][1] = 15
        with self.assertRaisesRegex(ValueError, "fold padding"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_push_cannot_reuse_the_previous_depth(self):
        self.blocks[1]["steps"][5][3][1] = 0
        with self.assertRaisesRegex(ValueError, "fold push"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_pop_must_restore_one_level(self):
        self.blocks[4]["steps"][3][3][1] = -2
        with self.assertRaisesRegex(ValueError, "pop depth"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_swapping_parent_and_unvisited_child_is_invalid(self):
        self.blocks[4]["exit"][2][2:4] = [23, 24]
        with self.assertRaisesRegex(ValueError, "return link"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_context_field_must_be_owned(self):
        self.fn["loans"] = [24]
        with self.assertRaisesRegex(ValueError, "fold projection"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_resume_loads_must_be_in_storage_order(self):
        steps = self.blocks[4]["steps"]
        steps[:2] = steps[1::-1]
        with self.assertRaisesRegex(ValueError, "fold projection"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_branching_on_the_wrong_tag_is_rejected(self):
        self.blocks[2]["steps"][1][3][1] = 1
        with self.assertRaisesRegex(ValueError, "fold dispatch"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_extra_incoming_edge_cannot_bypass_tag_test(self):
        self.blocks[5] = {"steps": [], "exit": ["jump", 4, []]}
        with self.assertRaisesRegex(ValueError, "fold dispatch"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_second_child_cannot_replace_the_accumulator(self):
        self.blocks[4]["exit"][2][1] = 24
        with self.assertRaisesRegex(ValueError, "fold accumulator"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_another_projection_cannot_alias_a_pending_field(self):
        self.blocks[1]["steps"].insert(1, ["eval", 27, 0, ["field", 2, 3], [5], None])
        with self.assertRaisesRegex(ValueError, "fold input"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def leaf(self):
        self.blocks[5] = {"steps": [["eval", 27, 0, ["literal", 0], [], None],
                                    ["eval", 28, 0, ["compare", "="], [27, 7], None]],
                          "exit": ["branch", 28, 6, 7]}
        self.blocks[6] = {"steps": [["eval", 29, 0, ["immediate", 1], [], None]],
                          "exit": ["jump", 8, [29]]}
        self.blocks[7] = {"steps": [["dup", 3]], "exit": ["jump", 8, [3]]}
        self.blocks[8] = {"params": [30], "steps": [["eval", 31, 0, ["apply"], [3, 4], None]],
                          "exit": ["jump", 2, [30, 31, 6, 7]]}

    def test_only_the_last_callback_consumes_the_closure(self):
        self.leaf()
        ownership.traversal(self.fn, self.types, self.blocks)

    def test_unit_cannot_replace_the_callback_with_siblings_left(self):
        self.leaf()
        self.blocks[5]["exit"][2:] = [7, 6]
        with self.assertRaisesRegex(ValueError, "fold callback"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_leaf_callback_must_use_the_original_argument(self):
        self.leaf()
        self.blocks[8]["steps"][0][4] = [4, 3]
        with self.assertRaisesRegex(ValueError, "fold callback"):
            ownership.traversal(self.fn, self.types, self.blocks)

    def test_an_unchecked_callback_cannot_reach_the_resume_header(self):
        self.leaf()
        self.blocks[8]["exit"][2][0] = 31
        with self.assertRaisesRegex(ValueError, "fold callback"):
            ownership.traversal(self.fn, self.types, self.blocks)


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

    def test_an_integer_array_drop_has_its_own_proof(self):
        self.fn["arrayDrops"] = [[4, "proven"]]
        block = {"steps": [["eval", 4, 0, ["call", ["M", "build"]], [0], None], ["drop", 4]]}
        ownership.array_drops(self.fn, dict(self.fn["registers"]), {0: block})

    def test_a_raw_value_cannot_supply_a_buffer(self):
        self.fn["arrayDrops"] = [[4, "shadow"]]
        with self.assertRaisesRegex(ValueError, "array release evidence"):
            ownership.array_drops(self.fn, {4: "int"}, {})

    def test_a_checked_operation_is_not_a_release_proof(self):
        self.fn["arrayDrops"] = [[4, "checked"]]
        with self.assertRaisesRegex(ValueError, "array release evidence"):
            ownership.array_drops(self.fn, dict(self.fn["registers"]), {})

    def test_a_boxed_number_cannot_supply_an_array(self):
        self.fn["arrayDrops"] = [[4, "proven"]]
        block = {"steps": [["eval", 4, 0, ["box"], [0], None]]}
        with self.assertRaisesRegex(ValueError, "array producer"):
            ownership.array_drops(self.fn, dict(self.fn["registers"]), {0: block})

    def test_a_float_append_cannot_supply_integer_evidence(self):
        self.fn["arrayDrops"] = [[4, "shadow"]]
        block = {"steps": [["eval", 4, 0, ["native", ["push", "float"]], [0, 1], None]]}
        with self.assertRaisesRegex(ValueError, "integer array slot"):
            ownership.array_drops(self.fn, dict(self.fn["registers"]), {0: block})

    def test_slot_classes_use_canonical_label_order(self):
        record = app("#=a,b,c", app("Int"), app("Bool"), var(4))
        self.assertEqual(ownership.parameter_class(record, []), ["fixed", "int", "immediate", "dynamic"])

    def test_option_markers_have_distinct_layouts(self):
        ownership.group(["optionCast"], [0], "pointerOption", {0: "option"})
        with self.assertRaisesRegex(ValueError, "option conversion"):
            ownership.group(["optionCast"], [0], "pointerOption", {0: "word"})

    def test_pop_registers_own_the_fields_and_exclude_the_presence_tag(self):
        pop = ["optionalFields", 3]
        self.assertEqual(ownership.owner_width(pop), 3)
        ownership.group(["empty"], [], pop, {})
        ownership.group(["tagged", 1], [0], pop, {0: ["fields", 3]})
        ownership.group(["unpack", 1], [0], ["fields", 3], {0: pop})
        ownership.group(["optionCast"], [0], "pointerOption", {0: pop})
        ownership.group(["optionCast"], [0], pop, {0: "pointerOption"})

    def test_an_absent_pop_has_no_fields_to_take(self):
        with self.assertRaisesRegex(ValueError, "absent option"):
            ownership.group(["unpack", 0], [0], ["fields", 2], {0: ["optionalFields", 2]})

    def test_a_pop_cannot_silently_drop_one_of_its_owners(self):
        with self.assertRaisesRegex(ValueError, "wrong extracted payload"):
            ownership.group(["unpack", 1], [0], ["fields", 2], {0: ["optionalFields", 3]})

    def test_a_pop_cannot_use_a_sentinel_conversion(self):
        with self.assertRaisesRegex(ValueError, "option conversion"):
            ownership.group(["optionCast"], [0], "option", {0: ["optionalFields", 2]})

    def test_only_supported_pop_widths_are_valid(self):
        with self.assertRaisesRegex(ValueError, "unknown representation"):
            ownership.owner_width(["optionalFields", 4])


def var(n):
    return ["parameter", n]


def app(name, *args):
    return ["apply", name, list(args)]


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

    def test_an_immediate_slot_moves_as_a_word(self):
        self.take[3][1][1] = self.put[3][1][1] = "immediate"
        self.verify()

    def test_an_immediate_slot_cannot_restore_a_potential_owner(self):
        self.take[3][1][1] = "immediate"
        with self.assertRaisesRegex(ValueError, "invalid slot restore"):
            self.verify()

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

    def test_compiled_owners_include_the_transferred_storage(self):
        self.assertEqual(ownership.project(self.entry, {}), {
            "id": -1, "borrowed": [False], "blocks": [{
                "id": 0, "params": [0],
                "steps": [{"eval": {"result": 2, "raw": False, "operands": [[0, True]], "reuse": None}},
                          {"reset": [0, ownership.RESET]},
                          {"eval": {"result": 1, "raw": False, "operands": [[2, False]], "reuse": ownership.RESET}}],
                "paths": [{"drops": [], "transfers": [1]}]}]})

    def test_direct_load_preserves_the_field_transfer(self):
        self.entry["counts"] = [[0, ["fixed", "int"]]]
        before = ownership.project(self.entry, {})
        self.entry["compactFields"] = [[2, "int"]]
        self.assertEqual(before, ownership.project(self.entry, {}))

    def test_a_boxed_integer_cannot_use_an_immediate_field_class(self):
        self.entry.update(counts=[[0, ["fixed", "int"]]], compactFields=[[2, "immediate"]])
        with self.assertRaisesRegex(ValueError, "parameter layout"):
            ownership.project(self.entry, {})

    def test_a_projection_cannot_use_conflicting_compact_field_classes(self):
        self.entry["compactFields"] = [[2, "uniform"], [2, "immediate"]]
        with self.assertRaisesRegex(ValueError, "invalid compact field evidence"):
            ownership.project(self.entry, {})

    def test_a_dynamic_field_needs_runtime_layout_decoding(self):
        self.entry["compactFields"] = [[2, "dynamic"]]
        with self.assertRaisesRegex(ValueError, "invalid compact field evidence"):
            ownership.project(self.entry, {})

    def test_a_raw_float_result_cannot_be_a_uniform_load(self):
        self.entry["compactFields"] = [[2, "uniform"]]
        self.entry["registers"][-1][1] = "float"
        with self.assertRaisesRegex(ValueError, "invalid compact field evidence"):
            ownership.project(self.entry, {})

    def test_a_constructor_is_not_a_direct_projection(self):
        self.entry["compactFields"] = [[1, "uniform"]]
        with self.assertRaisesRegex(ValueError, "invalid compact field load"):
            ownership.project(self.entry, {})

    def test_a_parameter_cannot_bypass_counting_as_an_immediate_field(self):
        self.entry["compactFields"] = [[0, "immediate"]]
        with self.assertRaisesRegex(ValueError, "block parameter"):
            ownership.project(self.entry, {})

    def test_ninth_bit_can_force_an_extended_header(self):
        self.entry["compactFields"] = [[2, "uniform"]]
        self.read_at(0, 9)

    def test_direct_load_stays_within_the_declared_product(self):
        self.entry["compactFields"] = [[2, "uniform"]]
        self.read_at(1, 1)

    def read_at(self, slot, width):
        self.block["steps"][0][3] = ["field", slot, width]
        with self.assertRaisesRegex(ValueError, "invalid compact field load"):
            ownership.project(self.entry, {})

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

    def descent(self):
        self.scan()
        self.entry.update(cursors=[], peeks=[[2, 0]], projections=[[2, False]], compactFields=[[2, "uniform"]])
        self.block["steps"][0][3] = ["field", 2, 3]

    def test_a_uniform_successor_can_use_its_own_borrowed_parameter(self):
        self.descent()
        checked = ownership.project(self.entry, {})
        self.assertEqual(checked["blocks"][0]["paths"], [{"transfers": [0, 2], "drops": []}])

    def test_a_surviving_unrelated_root_cannot_supply_a_borrowed_successor(self):
        self.descent()
        self.entry["parameters"].append(1)
        self.entry["loans"].append(1)
        self.entry["signature"].update(arguments=["word", "word"], borrowed=[True, True])
        self.block["params"].append(1)
        self.block["exit"] = ["recur", [0, 2]]
        with self.assertRaisesRegex(ValueError, "own borrowed parameter"):
            ownership.project(self.entry, {})

    def test_lending_a_slot_does_not_authorize_a_consuming_loop_argument(self):
        self.descent()
        self.entry["signature"]["borrowed"] = [False]
        self.entry["loans"] = [2]
        with self.assertRaisesRegex(ValueError, "own borrowed parameter"):
            ownership.project(self.entry, {})

    def test_a_loop_successor_needs_explicit_uniform_layout_evidence(self):
        self.descent()
        self.entry["compactFields"] = []
        with self.assertRaisesRegex(ValueError, "own borrowed parameter"):
            ownership.project(self.entry, {})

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

    def return_slot(self):
        self.lend()
        self.entry["signature"].update(borrowed=[True], borrowedFrom=0)
        self.entry["loans"].insert(0, 0)
        self.block.update(steps=self.block["steps"][:3], exit=["return", 3])

    def test_a_result_loan_returns_no_additional_owner(self):
        self.return_slot()
        result = ownership.project(self.entry, {})
        self.assertEqual(result["blocks"][0]["paths"], [{"transfers": [0, 2, 3], "drops": []}])

    def test_a_different_live_parameter_cannot_protect_the_return(self):
        self.return_slot()
        self.entry["signature"].update(arguments=["word", "word"], borrowed=[True, True], borrowedFrom=1)
        self.entry["parameters"].append(1)
        self.entry["loans"].append(1)
        self.block["params"].append(1)
        with self.assertRaisesRegex(ValueError, "wrong owner"):
            ownership.project(self.entry, {})

    def result_call(self):
        self.lend()
        self.block["steps"][1][3:5] = [["call", ["M", "read$borrowed1"]], [4, 0]]
        layout = dict(arguments=["int", "word"], borrowed=[False, True], result="word", reuse=None)
        return {("M", "read"): dict(layout, offersLoan=1), ("M", "read$borrowed1"): dict(layout, borrowedFrom=1)}

    def test_returned_slot_follows_the_designated_argument(self):
        calls = self.result_call()
        projected = ownership.project(self.entry, calls)
        self.assertEqual(projected["blocks"][0]["paths"], [{"transfers": [1, 2, 3], "drops": []}])

    def test_a_result_call_cannot_create_an_untracked_owner(self):
        calls = self.result_call()
        self.entry.update(loans=[], peeks=[])
        with self.assertRaisesRegex(ValueError, "tracked loan"):
            ownership.project(self.entry, calls)

    def test_a_result_call_checks_its_partner(self):
        calls = self.result_call()
        del calls["M", "read"]
        with self.assertRaisesRegex(ValueError, "disagrees with the ordinary call"):
            ownership.project(self.entry, calls)

    def test_borrowed_symbol_cannot_be_a_function_value(self):
        calls = self.result_call()
        self.block["steps"][1][3][0] = "global"
        with self.assertRaisesRegex(ValueError, "tracked loan"):
            ownership.project(self.entry, calls)

    def test_a_result_call_requires_a_lent_parameter(self):
        calls = self.result_call()
        calls["M", "read$borrowed1"]["borrowed"][1] = False
        with self.assertRaisesRegex(ValueError, "invalid borrowed result source"):
            ownership.project(self.entry, calls)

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

    def test_an_argument_cannot_consume_the_borrowed_callbacks_root(self):
        self.lend()
        self.block["steps"][3][3:5] = [["applyBorrowed"], [3, 0]]
        with self.assertRaisesRegex(ValueError, "outlives its owner"):
            ownership.project(self.entry, {})

    def test_the_callee_cannot_transfer_a_borrowed_argument(self):
        self.lend()
        self.block["steps"][3][3:5] = [["applyBorrowed"], [3, 2]]
        with self.assertRaisesRegex(ValueError, "transferred a borrowed slot"):
            ownership.project(self.entry, {})

    def test_a_duplicate_cannot_mask_a_slot_transfer(self):
        self.lend()
        self.block["steps"].insert(3, ["dup", 3])
        with self.assertRaisesRegex(ValueError, "count operation"):
            ownership.project(self.entry, {})

    def test_seven_words_and_a_raw_tag(self):
        result = ["result", 7, 2]
        self.assertEqual(ownership.owner_width(result), 7)
        self.assertEqual(ownership.payload(result, 1), ["fields", 2])

    def test_pair_of_uniform_owners(self):
        self.assertEqual(ownership.owner_width(["fields", 2]), 2)

    def test_an_oversized_result_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "unknown representation"):
            ownership.owner_width(["result", 8, 0])

    def test_zero_width_does_not_mean_one_split_field(self):
        with self.assertRaisesRegex(ValueError, "unknown representation"):
            ownership.owner_width(["result", 1, 2])

    def test_result_with_one_intact_arm(self):
        self.assertEqual(ownership.payload(["result", 0, 3], 0), "word")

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
