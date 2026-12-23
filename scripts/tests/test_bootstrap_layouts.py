"""Check the data observations at their original compiler boundary."""

from copy import deepcopy
import hashlib
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_layouts as layouts
from bootstrap_observations import Difference
import bootstrap_rebuild as rebuild


def atom(name):
    return ["apply", name, []]


def variant(tag, fields, mask=0):
    return {"name": f"M.C{tag}", "tag": tag, "width": len(fields), "mask": mask, "fields": fields}


def union(fields, mask=0):
    return {"arity": 0, "hidden": False, "variants": [variant(0, []), variant(1, fields, mask)],
            "immediate": 0, "boxed": 1, "alwaysBoxed": False, "plain": True}


class DataShapes(unittest.TestCase):
    def setUp(self):
        self.case = {"kind": "constructorShape", "origin": "crates/fai-rc/src/data_shapes.rs",
                     "query": True, "library": "sdk", "focus": "M.fai", "files": [["M.fai", "module M"]],
                     "test": "data_shapes::tests::inspect", "name": "T"}
        self.decl = union([atom("Int"), atom("Float")], 2)
        self.items = {"M.T": self.decl}

    def test_shape_joins_slots_but_excludes_nullary_tags_from_allocated_bounds(self):
        self.decl["variants"].extend([variant(2, [atom("Float")], 1), variant(3, [])])
        self.decl.update(immediate=None, boxed=None)
        self.assertEqual(layouts.answer(self.case, self.items), {
            "max_tag": 2, "max_fields": 2, "scalars": 3, "boxed_tag": None,
            "immediate_tag": None, "always_boxed": False, "resource_free": False})

    def test_signed_word_represents_bit_sixty_three(self):
        self.items["M.T"] = union([atom("Int")] * 63 + [atom("Float")] * 2, -(1 << 63))
        self.assertEqual(layouts.answer(self.case, self.items)["scalars"], 1 << 63)

    def test_mask_cannot_wrap_past_the_final_bit(self):
        self.items["M.T"] = union([atom("Int")] * 64 + [atom("Float")], 1)
        with self.assertRaisesRegex(Difference, "physical scalar slots"):
            layouts.answer(self.case, self.items)

    def test_generic_fields_cannot_be_claimed_as_scalar_slots(self):
        self.items["M.T"] = dict(union([["parameter", 0]], 1), arity=1, plain=False)
        with self.assertRaisesRegex(Difference, "physical scalar slots"):
            layouts.answer(self.case, self.items)

    def test_typed_fields_and_arity_must_agree(self):
        self.decl["variants"][1]["width"] = 1
        with self.assertRaisesRegex(ValueError, "ordinal or width"):
            layouts.answer(self.case, self.items)

    def test_tag_order_cannot_change(self):
        self.decl["variants"].reverse()
        with self.assertRaisesRegex(ValueError, "ordinal or width"):
            layouts.answer(self.case, self.items)

    def test_unique_tag_requires_exactly_one_boxed_alternative(self):
        self.decl["variants"].append(variant(2, [atom("Int")]))
        with self.assertRaisesRegex(Difference, "boxed tag"):
            layouts.answer(self.case, self.items)

    def test_false_boxed_proof_rejected(self):
        self.decl["alwaysBoxed"] = True
        with self.assertRaisesRegex(Difference, "all alternatives boxed"):
            layouts.answer(self.case, self.items)

    def test_mutual_cycle_without_resources_is_traversable(self):
        self.case["kind"] = "resourceFree"
        self.items = {"M.T": union([atom("M.U")]), "M.U": union([atom("M.T"), atom("Int")])}
        self.assertIs(layouts.answer(self.case, self.items), True)

    def test_cycle_does_not_hide_a_resource_in_a_sibling(self):
        self.case["kind"] = "resourceFree"
        self.items = {"M.T": union([atom("M.U")]), "M.U": union([atom("Io.Reader"), atom("M.T")])}
        with self.assertRaisesRegex(Difference, "resource traversal"):
            layouts.answer(self.case, self.items)

    def test_hidden_input_cannot_justify_delayed_release(self):
        self.decl["hidden"] = True
        with self.assertRaisesRegex(Difference, "resource traversal"):
            layouts.answer(self.case, self.items)

    def test_wrong_typed_replay_detected(self):
        self.case.update(kind="resourceFree", expected=True)
        with self.assertRaisesRegex(Difference, "layout replay"):
            layouts.verify(self.case, {"layout": self.items, "answer": False})

    def test_only_source_helpers_can_issue_these_queries(self):
        self.case["origin"] = "crates/fai-rc/src/cases.rs"
        with self.assertRaisesRegex(ValueError, "layout fixture"):
            layouts.answer(self.case, self.items)


def observation(label, encoding, hooks):
    shape = {"arguments": [encoding], "result": encoding, "borrowed": [False]}
    definition = {"id": ["M", "probe"], "entry": {"signature": shape}}
    blocks = [{"ops": [{"call": [hook, [0]]} for hook in hooks]}]
    instructions = {"functions": [{"signature": {"name": label}}, {"blocks": blocks}]}
    return {"definition": definition, "owned": rebuild.digest(definition),
            "instructions": instructions, "batch": rebuild.digest(instructions)}


class OptionChecks(unittest.TestCase):
    def setUp(self):
        self.case = {"origin": "crates/fai-core/src/niche.rs", "test": "niche::tests::option_of_string",
                     "name": "probe", "query": True, "expected": "A"}
        ty = ["apply", "Prelude.Option", [atom("String")]]
        self.view = {"source": {"signature": [1, ["apply", "->", [ty, atom("!"), ty]]]}}
        self.control = dict(observation("probe_v_v", "word", ["probe_v_v"]), typed=rebuild.digest(self.view))
        self.facts = observation("probe_q_q", "pointerOption", [
            "fai_std_to_niche_a", "probe_q_q", "fai_niche_a_to_std"])
        self.facts.update(view=self.view, typed=self.control["typed"], control=self.control, answer="A")

    def test_control_and_direct_boundary_are_observed_together(self):
        self.assertEqual(layouts.verify_option(self.case, self.facts), {"optionLayout": 1, "optionBridges": 2})

    def test_wrong_result_conversion_is_rejected(self):
        self.facts.update(observation("probe_q_q", "pointerOption", [
            "fai_std_to_niche_a", "probe_q_q", "fai_niche_b_to_std"]))
        with self.assertRaisesRegex(Difference, "first-class option"):
            layouts.verify_option(self.case, self.facts)

    def test_a_user_option_must_keep_its_own_identity(self):
        self.view["source"]["signature"][1][2][0][1] = "M.Option"
        self.control["typed"] = self.facts["typed"] = rebuild.digest(self.view)
        with self.assertRaisesRegex(Difference, "Prelude declaration"):
            layouts.verify_option(self.case, self.facts)

    def test_control_cannot_share_the_default_representation(self):
        self.control.update(observation("probe_q_q", "pointerOption", [
            "fai_std_to_niche_a", "probe_q_q", "fai_niche_a_to_std"]))
        with self.assertRaisesRegex(Difference, "representation"):
            layouts.verify_option(self.case, self.facts)

    def test_option_ownership_must_transfer_at_the_call(self):
        self.facts["definition"]["entry"]["signature"]["borrowed"] = [True]
        self.facts["owned"] = rebuild.digest(self.facts["definition"])
        with self.assertRaisesRegex(Difference, "owned option"):
            layouts.verify_option(self.case, self.facts)


def fingerprint(instructions, build):
    key = hashlib.sha256(b'["fai-object-v1","' + build.encode() + b'",' + instructions + b']').hexdigest()
    facts = {"name": "M.f", "identity": build, "request": instructions.decode(), "answer": key, "hit": False,
             "memory": False, "object": "c" * 64, "artifact": "c" * 64, "batch": hashlib.sha256(instructions).hexdigest()}
    return {"assertions": {"objectKey": 1}, "evidence": facts}


class Fingerprints(unittest.TestCase):
    def setUp(self):
        first = {"origin": "crates/fai-core/src/fingerprint.rs", "query": True,
                 "test": "fingerprint::tests::distinct", "name": "f", "kind": "objectKey", "expected": "bodyA"}
        self.cases = [first, dict(first, expected="bodyB")]
        self.rows = [fingerprint(b'{"code":1}', "a" * 64), fingerprint(b'{"code":2}', "a" * 64)]

    def test_the_relations_survive_different_instruction_encodings(self):
        layouts.key_relations(self.cases, self.rows)

    def test_a_changed_build_identity_cannot_prove_a_changed_body_matters(self):
        self.rows[1] = fingerprint(b'{"code":1}', "b" * 64)
        with self.assertRaisesRegex(Difference, "common compilation identity"):
            layouts.key_relations(self.cases, self.rows)

    def test_identical_objects_cannot_hide_a_stale_key(self):
        self.rows[1] = deepcopy(self.rows[0])
        with self.assertRaisesRegex(Difference, "key relationships"):
            layouts.key_relations(self.cases, self.rows)

    def test_a_saved_key_must_match_the_actual_ordered_request(self):
        self.rows[1]["evidence"]["request"] = '{"code": 2}'
        with self.assertRaisesRegex(Difference, "object-store key"):
            layouts.key_relations(self.cases, self.rows)

    def test_a_repeated_read_in_one_process_cannot_substitute_for_a_clean_build(self):
        self.rows[1]["evidence"]["memory"] = True
        with self.assertRaisesRegex(ValueError, "fresh database"):
            layouts.key_relations(self.cases, self.rows)

    def test_independent_recompilation_must_match_the_cached_object(self):
        self.rows[0]["evidence"]["artifact"] = "b" * 64
        with self.assertRaisesRegex(Difference, "compiled object"):
            layouts.key_relations(self.cases, self.rows)
