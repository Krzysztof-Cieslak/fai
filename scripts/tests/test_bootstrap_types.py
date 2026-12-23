"""Structural type comparisons, local variable sharing and reviewed substitutions."""

from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_rebuild as rebuild
import bootstrap_types as types
import compiler


def var(index):
    return ["parameter", index]


def apply(name, *children):
    return ["apply", name, list(children)]


INT = apply("Int")
BOOL = apply("Bool")


def pair(rust, fai, *, names=None):
    labels = names or [f"v{i}" for i in range(len(rust))]
    reference = {"M.f": {"visibility": "private", "value": INT, "locals": list(zip(labels, rust, strict=True))}}
    candidate = {"M.f": {"value": INT, "locals": [[name, ""] for name in labels], "solved": fai}}
    return reference, candidate


class StructuralTypes(unittest.TestCase):
    def test_rename_one_variable_across_multiple_binders(self):
        left, right = pair([var(["value", 3]), var(["value", 3])], [var(9), var(9)])
        result, proofs = types.compare(left, right)
        self.assertEqual(proofs, {})
        self.assertEqual(result["exactBodies"], 1)
        self.assertEqual(result["binders"], 2)

    def test_unrelated_signature_and_body_variable_spaces(self):
        left, right = pair([BOOL], [var(0)])
        left["M.f"]["value"] = var(["value", 0])
        right["M.f"]["value"] = var(0)
        result, proofs = types.compare(left, right)
        self.assertEqual(result["exactSignatures"], 1)
        self.assertEqual(proofs["M.f"]["locals"]["substitution"], [BOOL])

    def test_a_monomorphic_source_cannot_impersonate_polymorphism(self):
        with self.assertRaisesRegex(ValueError, "concrete Fai type"):
            types.compare(*pair([var(["value", 0])], [INT]))

    def test_a_variable_cannot_change_its_type_between_binders(self):
        with self.assertRaisesRegex(ValueError, "inconsistent substitution"):
            types.compare(*pair([INT, BOOL], [var(4), var(4)]))

    def test_effect_and_type_variables_with_equal_numbers_stay_distinct(self):
        expected = apply("->", var(["value", 1]), var(["effect", 1]), BOOL)
        candidate = apply("->", var(1), var(2), BOOL)
        _, proofs = types.compare(*pair([expected], [candidate]))
        self.assertEqual(proofs, {})

    def test_effect_and_value_cannot_share_one_candidate_variable(self):
        expected = apply("->", var(["value", 1]), var(["effect", 1]), BOOL)
        with self.assertRaisesRegex(ValueError, "variable kind"):
            types.compare(*pair([expected], [apply("->", var(0), var(0), BOOL)]))

    def test_a_mislabelled_rust_variable_is_not_an_alpha_renaming(self):
        with self.assertRaisesRegex(ValueError, "variable kind"):
            types.compare(*pair([var(["effect", 2])], [var(2)]))

    def test_rust_must_identify_the_namespace_of_each_variable(self):
        with self.assertRaisesRegex(ValueError, "variable kind"):
            types.compare(*pair([var(1)], [var(2)]))

    def test_duplicate_effect_labels_are_invalid_even_if_both_answers_agree(self):
        invalid = apply("->", INT, apply("!Console,Console"), BOOL)
        with self.assertRaisesRegex(ValueError, "effect row"):
            types.compare(*pair([invalid], [invalid]))

    def test_generalized_variables_can_share_a_single_reference_variable(self):
        result, proofs = types.compare(*pair([var(["value", 3])] * 2, [var(1), var(2)]))
        self.assertEqual(proofs["M.f"]["locals"]["changes"], ["sharing"])
        self.assertEqual(result["specialized"], {"locals": 1, "signature": 0})

    def test_missing_alias_cannot_be_ignored(self):
        left, right = pair([INT, INT], [INT, INT], names=["xs", "alias"])
        left["M.f"]["locals"].pop()
        with self.assertRaisesRegex(types.Difference, "local bindings"):
            types.compare(left, right)

    def test_successive_uses_of_a_shadowed_name_stay_in_order(self):
        with self.assertRaisesRegex(ValueError, "type constructor"):
            types.compare(*pair([INT, BOOL], [BOOL, INT], names=["x", "x"]))

    def test_type_constructors_with_the_same_printed_suffix_remain_distinct(self):
        with self.assertRaisesRegex(ValueError, "type constructor"):
            types.compare(*pair([apply("A.Node")], [apply("B.Node")]))

    def test_a_missing_local_type_is_not_a_shorter_environment(self):
        with self.assertRaises(ValueError):
            types.compare(*pair([INT, BOOL], [INT]))

    def test_definition_set_must_match(self):
        reference, _ = pair([INT], [INT])
        with self.assertRaisesRegex(ValueError, "definition sets"):
            types.compare(reference, {})

    def test_an_exported_signature_must_match_without_specialization(self):
        left, right = pair([INT], [INT])
        left["M.f"]["visibility"] = "internal"
        right["M.f"]["value"] = var(2)
        with self.assertRaisesRegex(ValueError, "different exported signature"):
            types.compare(left, right)

    def test_equal_invalid_arrows_do_not_count_as_a_match(self):
        invalid = apply("->", INT, BOOL)
        with self.assertRaisesRegex(ValueError, "invalid compiler arrow"):
            types.compare(*pair([invalid], [invalid]))

    def test_unknown_parameter_kinds_are_rejected_before_renaming(self):
        with self.assertRaisesRegex(ValueError, "variable kind"):
            types.compare(*pair([var(["unknown", 0])], [var(7)]))

    def test_a_private_specialization_is_recorded_separately(self):
        left, right = pair([INT], [INT])
        right["M.f"]["value"] = var(2)
        summary, proofs = types.compare(left, right)
        self.assertEqual(summary["specialized"], {"signature": 1, "locals": 0})
        self.assertEqual(proofs["M.f"]["signature"]["substitution"], [INT])


class RowSubstitution(unittest.TestCase):
    def test_repeated_tail_receives_the_same_residual_in_canonical_order(self):
        templates = [apply("#+x", INT, var(5)), apply("#+a", BOOL, var(5))]
        targets = [apply("#=b,x", BOOL, INT), apply("#=a,b", BOOL, BOOL)]
        _, result = types.compare(*pair(targets, templates))
        self.assertEqual(result["M.f"]["locals"]["substitution"], [apply("#=b", BOOL)])

    def test_empty_closed_suffix_remains_closed(self):
        _, result = types.compare(*pair([apply("#=x", INT)], [apply("#+x", INT, var(0))]))
        self.assertEqual(result["M.f"]["locals"]["substitution"], [apply("#=")])

    def test_open_suffix_keeps_its_original_variable(self):
        source = apply("#+a", INT, var(0))
        target = apply("#+a,b", INT, BOOL, var(["row", 8]))
        _, result = types.compare(*pair([target], [source]))
        self.assertEqual(result["M.f"]["locals"]["substitution"], [apply("#+b", BOOL, var(0))])

    def test_different_slices_of_a_shared_row_must_agree(self):
        templates = [apply("#+a", INT, var(0)), apply("#+b", INT, var(0))]
        targets = [apply("#=a,c", INT, BOOL), apply("#=b,d", INT, BOOL)]
        with self.assertRaisesRegex(ValueError, "inconsistent substitution"):
            types.compare(*pair(targets, templates))

    def test_missing_required_field_cannot_be_supplied_by_a_tail(self):
        with self.assertRaisesRegex(ValueError, "missing required"):
            types.compare(*pair([apply("#=y", INT)], [apply("#+x", INT, var(2))]))

    def test_substitution_may_not_overwrite_a_fixed_field(self):
        with self.assertRaisesRegex(ValueError, "incompatible record"):
            types.substitute(apply("#+x", INT, var(0)), {0: apply("#=x", BOOL)})

    def test_noncanonical_row_field_order_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "noncanonical record"):
            types.record(apply("#=y,x", INT, BOOL))

    def test_an_open_row_must_retain_its_tail_variable(self):
        invalid = apply("#+x", INT, BOOL)
        with self.assertRaisesRegex(ValueError, "open row tail"):
            types.compare(*pair([invalid], [invalid]))


class TypeEvidence(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name)
        self.host = {"sourceId": "rust"}
        self.sources = {"M.fai": "digest"}
        left, right = pair([INT], [var(7)])
        self.rust = {"definitions": left, "compiler": self.host, "schemaVersion": 1}
        self.fai = {"bindings": right, "schemaVersion": 1, "ok": True, "diagnostics": [], "warnings": []}
        self.summary, self.proofs = types.compare(left, right)
        rebuild.write(self.path / "rust.json", self.rust)
        rebuild.write(self.path / "fai.json", self.fai)
        rebuild.write(self.path / "sources.json", self.sources)
        rebuild.write(self.path / "substitutions.json", self.proofs)
        ledger = self.path / "type-specializations.tsv"
        ledger.write_bytes(types.inventory(self.proofs).encode())
        self.approved = compiler.file_digest(ledger)

    def verify(self):
        return types.verify(self.path, self.host, self.sources, self.approved)

    def test_reconstruct_the_reviewed_vector_from_raw_answers(self):
        self.assertEqual(self.verify()["proofs"], self.summary["proofs"])

    def test_a_changed_substitution_is_rejected(self):
        forged = deepcopy(self.proofs)
        forged["M.f"]["locals"]["substitution"][0] = BOOL
        rebuild.write(self.path / "substitutions.json", forged)
        with self.assertRaisesRegex(types.Difference, "type substitutions"):
            self.verify()

    def test_unreviewed_change_fails_even_if_a_new_substitution_exists(self):
        self.rust["definitions"]["M.f"]["locals"] = [["v0", BOOL]]
        _, proofs = types.compare(self.rust["definitions"], self.fai["bindings"])
        rebuild.write(self.path / "rust.json", self.rust)
        rebuild.write(self.path / "substitutions.json", proofs)
        (self.path / "type-specializations.tsv").write_bytes(types.inventory(proofs).encode())
        with self.assertRaisesRegex(ValueError, "unreviewed"):
            self.verify()

    def test_unrelated_source_groups_are_rejected(self):
        rebuild.write(self.path / "sources.json", {"M.fai": "a different digest"})
        with self.assertRaisesRegex(types.Difference, "source inventory"):
            self.verify()

    def test_duplicate_definition_keys_cannot_hide_an_observation(self):
        path = self.path / "rust.json"
        path.write_bytes(path.read_bytes().replace(b'"M.f":', b'"M.f":{},"M.f":'))
        with self.assertRaisesRegex(ValueError, "duplicate key"):
            self.verify()
