"""Public diagnostics selected from recorded compiler tests and their retained replies."""

from copy import deepcopy
import hashlib
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_diagnostics as diagnostics
import bootstrap_rebuild as rebuild


class DiagnosticSources(unittest.TestCase):
    def setUp(self):
        self.corpus = {key: {} for key in diagnostics.GROUPS}
        self.source = {"files": [["M.fai", "module M\nlet n = 42"]], "library": "bare"}
        self.corpus["fai-types"]["one"] = [self.source]

    def test_one_public_project_can_retain_both_original_environments(self):
        self.corpus["fai-resolve"]["two"] = [{**self.source, "library": "sdk"}]
        [row] = diagnostics.selection(self.corpus).values()
        self.assertEqual(row["tests"], ["fai-types::one", "fai-resolve::two"])
        self.assertEqual(row["origins"], ["bare", "sdk"])

    def test_a_repeated_read_does_not_duplicate_the_rust_identity(self):
        self.corpus["fai-types"]["one"].append(self.source)
        [row] = diagnostics.selection(self.corpus).values()
        self.assertEqual(row["tests"], ["fai-types::one"])

    def test_a_generated_input_retains_its_own_property_path(self):
        self.corpus["fai-types"]["prop_tests::law"] = [self.source]
        [row] = diagnostics.selection(self.corpus).values()
        self.assertEqual(row["tests"], ["fai-types::one"])

    def test_an_embedded_observation_never_grants_a_disk_path_privileges(self):
        self.corpus["fai-types"]["extra"] = [{**self.source, "library": "embedded"}]
        [row] = diagnostics.selection(self.corpus).values()
        self.assertEqual(row["tests"], ["fai-types::one"])

    def test_multiple_inputs_at_one_path_are_rejected(self):
        self.source["files"].append(["M.fai", "module Replaced"])
        with self.assertRaisesRegex(ValueError, "source group"):
            diagnostics.selection(self.corpus)

    def test_paths_stay_in_the_isolated_project(self):
        self.source["files"][0][0] = "../M.fai"
        with self.assertRaisesRegex(ValueError, "ordinary compiler input"):
            diagnostics.selection(self.corpus)

    def test_a_removed_source_cannot_survive_an_edit(self):
        with tempfile.TemporaryDirectory() as temp:
            project = Path(temp)
            first = {"A.fai": "module A\n", "M.fai": "module M\nlet bad = 1 + true"}
            last = {"M.fai": "module M\n// λ\r\nlet repaired = 1 + 2"}
            diagnostics.stage(project, {}, first)
            diagnostics.stage(project, first, last)
            self.assertFalse((project / "A.fai").exists())
            self.assertEqual((project / "M.fai").read_bytes(), last["M.fai"].encode())


class Observations(unittest.TestCase):
    def setUp(self):
        self.clean = {"status": 0, "reply": {"schemaVersion": 1, "ok": True, "diagnostics": []}}
        issue = {"severity": "error", "code": "FAI3001", "message": "mismatch", "help": "use Int",
                 "primary": {"file": "M.fai", "byteStart": 11, "byteEnd": 12,
                             "start": {"line": 2, "column": 2}, "end": {"line": 2, "column": 3}},
                 "secondary": [], "suggestions": []}
        self.bad = {"status": 1, "reply": {"schemaVersion": 1, "ok": False, "diagnostics": [issue]}}
        self.programs = {"ok": {"tests": ["fai-types::accept"], "files": {"A.fai": "module A"}},
                         "bad": {"tests": ["fai-types::reject"], "files": {"M.fai": "module M\nλx"}}}
        self.events = [{"input": "ok", "rust": self.clean, "fai": deepcopy(self.clean)},
                       {"input": "bad", "rust": self.bad, "fai": deepcopy(self.bad)}]

    def verify(self):
        return diagnostics.verified(self.programs, self.events, {})

    def test_counts_use_distinct_programs_and_include_rejections(self):
        data = self.verify()
        self.assertEqual((data["programs"], data["accepted"], data["rejected"]), (2, 1, 1))
        self.assertEqual(data["codes"], {"FAI3001": 1})

    def test_a_help_change_with_the_same_code_fails(self):
        self.events[1]["fai"]["reply"]["diagnostics"][0].pop("help")
        with self.assertRaisesRegex(ValueError, "diagnostics differ"):
            self.verify()

    def test_a_different_range_fails(self):
        self.events[1]["fai"]["reply"]["diagnostics"][0]["primary"]["byteEnd"] += 1
        with self.assertRaisesRegex(ValueError, "diagnostics differ"):
            self.verify()

    def test_ordered_errors_cannot_be_swapped(self):
        first = self.bad["reply"]["diagnostics"][0]
        second = {**first, "code": "FAI2019"}
        self.bad["reply"]["diagnostics"].append(second)
        self.events[1]["fai"]["reply"]["diagnostics"].insert(0, second)
        with self.assertRaisesRegex(ValueError, "diagnostics differ"):
            self.verify()

    def test_a_missing_input_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "incomplete diagnostic"):
            diagnostics.verified(self.programs, self.events[1:], {})

    def test_an_unrelated_input_cannot_complete_the_sequence(self):
        self.events[1]["input"] = "ok"
        with self.assertRaisesRegex(ValueError, "reordered or repeated"):
            self.verify()

    def test_cannot_replace_a_status_with_a_boolean(self):
        self.clean["status"] = False
        with self.assertRaisesRegex(ValueError, "check response"):
            self.verify()

    def test_missing_error_on_both_sides_still_fails(self):
        self.bad["reply"]["diagnostics"].clear()
        self.events[1]["fai"] = deepcopy(self.bad)
        with self.assertRaisesRegex(ValueError, "severity and exit"):
            self.verify()

    def change_both(self, edit):
        issue = self.bad["reply"]["diagnostics"][0]
        edit(issue)
        self.events[1]["fai"] = deepcopy(self.bad)

    def test_matching_but_wrong_scalar_column_fails(self):
        self.change_both(lambda d: d["primary"]["start"].update(column=3))
        with self.assertRaisesRegex(ValueError, "UTF-8 byte offset"):
            self.verify()

    def test_a_secondary_label_cannot_refer_to_a_previous_revision(self):
        def stale(issue):
            issue["secondary"] = [{"span": {**issue["primary"], "file": "A.fai"}, "label": "elsewhere"}]
        self.change_both(stale)
        with self.assertRaisesRegex(ValueError, "unknown source"):
            self.verify()

    def test_a_suggestion_cannot_split_a_multibyte_scalar(self):
        def broken(issue):
            issue["suggestions"] = [{"span": {**issue["primary"], "byteStart": 10}, "replacement": "y"}]
        self.change_both(broken)
        with self.assertRaises(UnicodeDecodeError):
            self.verify()

    def test_the_related_label_can_name_an_authenticated_standard_file(self):
        name = "<std>/collections/List.fai"
        def related(issue):
            issue["secondary"] = [{"span": {**issue["primary"], "file": name}, "label": "elsewhere"}]
        self.change_both(related)
        report = diagnostics.verified(self.programs, self.events, {name: "module M\nλx"})
        self.assertEqual(report["standard"], [name])
        self.assertEqual(report["locations"], {"primary": 1, "secondary": 1})

    def test_altered_standard_text_fails_its_source_check(self):
        name = "<std>/collections/List.fai"
        with self.assertRaisesRegex(ValueError, "verified SDK"):
            diagnostics.validate_sources({name: "changed"}, {name: "0" * 64})

    def test_a_daemon_restart_prevents_publication_and_reaps_the_clients(self):
        clients = Mock(tools=["reference", "candidate"], daemons=set())
        clients.status.side_effect = [[11, 22], [11, 33]]
        with tempfile.TemporaryDirectory() as temp, patch.object(diagnostics, "invoke", return_value=self.clean):
            project = Path(temp) / "src"
            with self.assertRaisesRegex(ValueError, "restarted"):
                diagnostics.compare(clients, project, {"one": {"files": {"M.fai": "module M"}}},
                                    Path(temp) / "diagnostics.jsonl", {})
            clients.stop.assert_called_once()


class DiagnosticIdentity(unittest.TestCase):
    def setUp(self):
        self.host = {"target": "test", "sourceId": "rust", "toolBuildId": "host"}
        source = rebuild.digest(["rust", {"input": "hash"}])
        manifest = {"hostToolBuildId": "host", "sources": source, "target": "test",
                    "compiler": "binary", "adapter": "native", "sdk": "sdk"}
        identity = hashlib.sha256(rebuild.canonical(manifest) + b"\n").hexdigest()
        self.record = {"manifest": manifest, "reference": self.host,
                       "client": {"sourceId": source, "toolBuildId": identity,
                                  "backendBuildId": identity, "target": "test"}}

    def verify(self):
        diagnostics.identity(self.record, self.host, {"input": "hash"}, "binary", "native", "sdk")

    def test_the_frozen_toolchain_is_accepted(self):
        self.verify()

    def test_an_unrelated_executable_is_rejected(self):
        self.record["manifest"]["compiler"] = "other"
        with self.assertRaisesRegex(ValueError, "different compiler"):
            self.verify()

    def test_a_different_client_cannot_reuse_the_manifest_identity(self):
        self.record["manifest"]["client"] = "other"
        with self.assertRaisesRegex(ValueError, "different compiler"):
            self.verify()
