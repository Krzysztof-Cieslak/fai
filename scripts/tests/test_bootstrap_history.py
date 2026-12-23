"""Check that an incremental replay preserves every source and observation."""

from copy import deepcopy
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cases as cases
import bootstrap_history as history
import bootstrap_observations as obs
import bootstrap_rebuild as rebuild


def recording(kind="backendEdits"):
    source = [["a", "module M\nlet f = 1\n"]]
    edited = [["a", "module M\n// 🌍\nlet f = 42\n"]]
    return {"test": "check_edits", "kind": kind, "library": "bare", "name": "", "focus": "a",
            "origin": "crates/fai-tests/tests/backend_incremental.rs", "query": True,
            "files": source, "expected": [edited, deepcopy(source)]}


def snapshot(group):
    def document(label, text):
        return {"label": label, "lines": text.count("\n") + 1,
                "sha256": hashlib.sha256(text.encode()).hexdigest(), "observation": rebuild.digest(text)}
    native = {"blocks": 1, "batch": "0" * 64, "owned": "1" * 64, "object": "2" * 64, "worker": "3" * 64}
    definition = {**native, "reply": "3" * 64, "typed": "4" * 64, "generated": {"M.f$loop$0": native}}
    return {"documents": [document(*item) for item in group], "bindings": ["M.f"],
            "frontend": rebuild.digest(group), "definitions": {"M.f": definition}}


def recorded(case):
    result = {"answer": [], "work": []}
    for index, group in enumerate(history.revisions(case)):
        row = snapshot(group)
        result["answer"].append({"files": group, "warm": row, "clean": deepcopy(row)})
        result["work"].append({"revision": index + 1, "warmWork": 20, "cleanWork": 50,
                               "cached": rebuild.digest(row), "cachedWork": 0})
    return result


class CoreChanges(unittest.TestCase):
    def setUp(self):
        self.case = {**recording(), "origin": "crates/fai-core/src/fuse.rs", "test": history.TOTALITY_EDIT}
        self.rows = []
        self.work = []
        for index in range(3):
            step = ["call", ["List", "map"]] if index == 2 else ["call", ["M", "run$loop$1"]]
            body = {"id": ["M", "run"], "entry": {"blocks": [{"steps": [["eval", 2, 0, step, [], None]]}]}}
            item = {"definition": body, "owned": rebuild.digest(body), "generated": {}}
            self.rows.append({"warm": {"definitions": {"M.run": item}}})
            self.work.append({"events": [{"lower": "M.run"}] if index != 1 else []})

    def verify(self):
        history.check_core_edits(self.case, {"answer": self.rows, "work": self.work})

    def test_only_losing_totality_reintroduces_the_ordinary_map(self):
        self.verify()

    def test_a_constant_implementation_change_does_not_relower_the_caller(self):
        self.work[1]["events"].append({"lower": "M.run"})
        with self.assertRaisesRegex(obs.Difference, "caller lowering"):
            self.verify()

    def test_a_stale_loop_cannot_pass_just_because_the_callee_changed(self):
        self.rows[2] = deepcopy(self.rows[1])
        with self.assertRaisesRegex(obs.Difference, "caller and generated loop"):
            self.verify()

    def test_a_change_to_an_unrelated_operation_is_not_the_map_barrier(self):
        item = self.rows[2]["warm"]["definitions"]["M.run"]
        item["definition"]["entry"]["blocks"][0]["steps"][0][3][1][1] = "other"
        item["owned"] = rebuild.digest(item["definition"])
        with self.assertRaisesRegex(obs.Difference, "partial callback"):
            self.verify()

    def test_a_second_name_cannot_supply_the_missing_body(self):
        item = self.rows[2]["warm"]["definitions"]["M.run"]
        item["definition"]["id"][1] = "other"
        with self.assertRaisesRegex(obs.Difference, "edited function identity"):
            self.verify()

    def test_edit_kind_is_bound_to_the_declaring_module(self):
        self.case["origin"] = "crates/fai-core/src/choices.rs"
        with self.assertRaisesRegex(ValueError, "invalid Core revision"):
            self.verify()


class EscapeHistory(unittest.TestCase):
    def setUp(self):
        self.case = {**recording(), "origin": history.ESCAPE, "test": history.ESCAPE_EDIT}
        self.case["expected"][1] = [["a", "module M\nlet f = 3\n"]]
        self.proof = recorded(self.case)
        for i, row in enumerate(self.proof["answer"]):
            body = {"closures": [[4, "heap" if i == 2 else "stack"]],
                    "blocks": [{"steps": [["eval", 4, 0, ["closure", 3], [1], None]]}]}
            definition = {"entry": body}
            warm = row["warm"]
            item = warm["definitions"].pop("M.f")
            item.update(definition=definition, owned=rebuild.digest(definition))
            warm["definitions"]["Caller.make"] = item
            warm["bindings"] = ["Caller.make"]
            row["clean"] = deepcopy(warm)
            self.proof["work"][i].update(cached=rebuild.digest(warm),
                                         events=[] if i == 1 else [{"ownership": "Caller.make"}])

    def test_only_a_retention_change_recomputes_the_placement(self):
        self.assertEqual(history.validate(self.case, self.proof)["backendEdits"], 3)

    def test_recomputing_identical_code_after_a_comment_fails(self):
        self.proof["work"][1]["events"].append({"ownership": "Caller.make"})
        with self.assertRaisesRegex(obs.Difference, "dependent ownership query"):
            history.validate(self.case, self.proof)

    def test_a_changed_result_needs_a_new_caller_query(self):
        self.proof["work"][2]["events"] = [{"ownership": "Helper.apply"}]
        with self.assertRaisesRegex(obs.Difference, "dependent ownership query"):
            history.validate(self.case, self.proof)

    def test_agreement_with_a_clean_but_incorrect_placement_is_insufficient(self):
        row = self.proof["answer"][2]
        row["warm"] = self.proof["answer"][0]["warm"]
        row["warm"] = {**row["warm"], "documents": row["clean"]["documents"]}
        row["clean"] = deepcopy(row["warm"])
        self.proof["work"][2]["cached"] = rebuild.digest(row["warm"])
        with self.assertRaisesRegex(obs.Difference, "callback storage"):
            history.validate(self.case, self.proof)


class RevisionTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.case = recording()
        self.evidence = recorded(self.case)

    def test_full_observation_includes_each_generated_definition(self):
        self.assertEqual(history.validate(self.case, self.evidence), {"backendEdits": 3, "editedObjects": 6})

    def test_capture_checks_test_binary(self):
        item = {**self.case, "kind": "query:backendEdits"}
        del item["query"]
        (self.root / "capture.jsonl").write_text(json.dumps(item) + "\n")
        with self.assertRaisesRegex(ValueError, "incremental test binary"):
            cases.read_cases(self.root, "fai-tests::type_queries", [item["test"]])
        binary = "fai-tests::backend_incremental"
        self.assertEqual(cases.read_cases(self.root, binary, [item["test"]])[item["test"]], [self.case])

    def test_two_revisions_must_differ(self):
        self.case["expected"] = [self.case["files"]]
        with self.assertRaisesRegex(ValueError, "no input changed"):
            history.revisions(self.case)

    def test_duplicate_label_after_edit(self):
        self.case["expected"][0].extend(self.case["files"])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            history.revisions(self.case)

    def test_later_source_group_cannot_be_skipped(self):
        self.evidence["answer"].pop()
        with self.assertRaisesRegex(obs.Difference, "revision count"):
            history.validate(self.case, self.evidence)

    def test_reactivation_retains_original_private_path(self):
        known = {}
        sources = [("../A", "one"), ("<std>/Prelude.fai", "λ\r\n")]
        a, b = history.write(self.root, known, sources)
        self.assertEqual((a.parent, b.parent), (self.root, self.root))
        self.assertEqual(b.read_bytes(), "λ\r\n".encode())
        self.assertEqual(history.write(self.root, known, []), [])
        self.assertFalse(a.exists() or b.exists())
        self.assertEqual(history.write(self.root, known, sources[::-1]), [b, a])

    def test_missing_source_in_registered_membership(self):
        with self.assertRaisesRegex(obs.Difference, "active sources"):
            history.collect({"ok": True, "diagnostics": [], "membership": []},
                            self.case, self.case["files"], ["a"])

    def test_empty_source_set_is_a_real_revision(self):
        case = recording("sourceEdits")
        case["expected"][0] = []
        self.assertEqual(history.revisions(case)[1], [])
        row = {"ok": True, "diagnostics": [], "membership": [], "sources": [], "bindings": {}}
        self.assertEqual(history.collect(row, case, [], [])["documents"], [])

    def test_user_sources_cannot_become_embedded(self):
        self.case["library"] = "embedded"
        with self.assertRaisesRegex(ValueError, "invalid edit recording"):
            history.revisions(self.case)

    def test_missing_source_location_invalidates_resolved_input(self):
        text = self.case["files"][0][1]
        document = {"path": "a", "sha256": hashlib.sha256(text.encode()).hexdigest(), "tree": {},
                    "lines": 3, "items": [], "module": "M", "dependencies": {"M.f": []}}
        row = {"ok": True, "diagnostics": [], "membership": ["a"], "sources": [document]}
        with self.assertRaisesRegex(ValueError, "locations"):
            history.collect(row, self.case, self.case["files"], ["a"])

    def test_error_messages_affect_the_compared_view(self):
        row = {"revision": 4, "work": {}, "diagnostics": [{"message": "undeclared name"}]}
        self.assertEqual(history.view(row), {"diagnostics": row["diagnostics"]})

    def test_warm_revision_cannot_use_a_stale_binding(self):
        self.evidence["answer"][1]["warm"]["bindings"] = []
        with self.assertRaisesRegex(obs.Difference, "incremental and clean"):
            history.validate(self.case, self.evidence)

    def test_cached_read_must_execute_no_queries(self):
        self.evidence["work"][1]["cachedWork"] = 1
        with self.assertRaisesRegex(ValueError, "revision work"):
            history.validate(self.case, self.evidence)

    def test_replacing_the_database_is_not_a_warm_edit(self):
        self.evidence["work"][1]["revision"] = 1
        with self.assertRaisesRegex(ValueError, "revision advance"):
            history.validate(self.case, self.evidence)

    def test_query_receipt_contains_both_observations_even_on_failure(self):
        self.evidence["answer"][1]["clean"]["definitions"]["M.f"]["object"] = "7" * 64
        result = {"status": "different", "observations": [{"evidence": self.evidence}]}
        [reply] = cases.query_replies([self.case], result)
        self.assertEqual(reply["value"], self.evidence["answer"])
        with self.assertRaisesRegex(obs.Difference, "incremental and clean"):
            history.validate(self.case, self.evidence)

    def change_both(self, edit, index=1):
        row = self.evidence["answer"][index]
        edit(row["warm"])
        row["clean"] = deepcopy(row["warm"])
        self.evidence["work"][index]["cached"] = rebuild.digest(row["warm"])

    def test_reverted_input_must_restore_its_original_result(self):
        self.change_both(lambda row: row.update(frontend="4" * 64), index=2)
        with self.assertRaisesRegex(obs.Difference, "reverted revision"):
            history.validate(self.case, self.evidence)

    def test_original_source_count_is_independently_known(self):
        self.change_both(lambda row: row["documents"][0].update(lines=2))
        with self.assertRaisesRegex(obs.Difference, "source snapshot"):
            history.validate(self.case, self.evidence)

    def test_lost_native_binding_is_not_an_empty_match(self):
        self.change_both(lambda row: row["bindings"].append("M.g"))
        with self.assertRaisesRegex(obs.Difference, "every native binding"):
            history.validate(self.case, self.evidence)

    def test_invalid_object_hash_in_a_generated_function(self):
        self.change_both(lambda row: row["definitions"]["M.f"]["generated"]["M.f$loop$0"].update(object=""))
        with self.assertRaisesRegex(ValueError, "incomplete native revision"):
            history.validate(self.case, self.evidence)

    def test_the_worker_uses_the_same_instructions_without_pic(self):
        unit = b'{"settings":{"optLevel":"speed","pic":false},"code":[1,2]}'
        batch = json.loads(unit)
        batch["settings"]["pic"] = True
        key = hashlib.sha256(unit).hexdigest()
        self.assertEqual(obs.worker_digest({"batch": batch, "workerDigest": key}), key)
        self.assertIs(batch["settings"]["pic"], True)

    def test_a_worker_unit_from_the_prior_revision_is_rejected(self):
        batch = {"settings": {"optLevel": "speed", "pic": True}, "code": [2, 1]}
        old = b'{"settings":{"optLevel":"speed","pic":false},"code":[1,2]}'
        with self.assertRaisesRegex(obs.Difference, "JIT unit transport"):
            obs.worker_digest({"batch": batch, "workerDigest": hashlib.sha256(old).hexdigest()})

    def test_analysis_must_report_the_generated_entry(self):
        report = {"ok": True, "converged": True, "rounds": 2,
                  "local": [{"key": ["M.f", -1]}], "program": [{"key": ["M.f", -1]}]}
        with self.assertRaisesRegex(ValueError, "missing locality"):
            history.locality_report(report, {"M.f": {"generated": {"M.f$loop$1": {}}}})

    def test_interprocedural_reasoning_keeps_site_identities(self):
        first = {"key": ["M.f", -1], "sites": [[0, 1, 2, "acquire", "local"]]}
        second = {"key": first["key"], "sites": [[0, 1, 4, "acquire", "call"]]}
        report = {"ok": True, "converged": True, "rounds": 2, "local": [first], "program": [second]}
        with self.assertRaisesRegex(obs.Difference, "site order"):
            history.locality_report(report, {"M.f": {"generated": {}}})

    def test_reordering_a_group_retains_the_input_revision(self):
        self.case["files"].append(["b", "module B"])
        self.case["expected"][0] = self.case["files"][::-1]
        data = recorded(self.case)
        data["work"][1]["revision"] = 1
        self.assertEqual(history.validate(self.case, data)["backendEdits"], 3)
