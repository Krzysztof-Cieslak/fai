"""Qualification requires independent observations and exact input coverage."""

from copy import deepcopy
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cases as cases
import bootstrap_measure as measure
import bootstrap_qualification as qualification
import bootstrap_rebuild as rebuild
import bootstrap_report as report
import bootstrap_verify as verify


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.parent = Path(temporary.name).resolve()
        self.path = self.parent / "edits.json"
        self.directory = self.parent / "edits-x"
        self.directory.mkdir()
        self.answer = {"ok": True}
        rebuild.write(self.directory / "result.json", self.answer)
        self.inputs = {"source": "a"}
        self.record = {"schemaVersion": 1, "part": "edits", "inputs": self.inputs,
                       "files": rebuild.inventory(self.directory), "directory": "edits-x"}
        rebuild.write(self.path, self.record)

    def test_reopen_measurements(self):
        self.assertEqual(qualification.completed(self.path, "edits", self.inputs), self.answer)

    def test_unexpected_artifact(self):
        (self.directory / "extra.o").touch()
        with self.assertRaisesRegex(ValueError, "modified"):
            qualification.completed(self.path, "edits", self.inputs)

    def test_modified_result(self):
        rebuild.write(self.directory / "result.json", {"ok": False})
        with self.assertRaisesRegex(ValueError, "modified"):
            qualification.completed(self.path, "edits", self.inputs)

    def test_changed_runner(self):
        with self.assertRaisesRegex(ValueError, "stale"):
            qualification.completed(self.path, "edits", {"source": "b"})

    def test_different_check(self):
        with self.assertRaisesRegex(ValueError, "stale"):
            qualification.completed(self.path, "tests", self.inputs)

    def test_outside_directory(self):
        rebuild.write(self.path, {**self.record, "directory": "../edits-x"})
        with self.assertRaisesRegex(ValueError, "invalid"):
            qualification.completed(self.path, "edits", self.inputs)


class CoverageReportTests(unittest.TestCase):
    def test_full_libraries_and_selected_integration_targets_have_separate_totals(self):
        suites = {name: {} for name in cases.targets()}
        suites["fai-types"] = {"observed": 4, "counterpart": 3}
        suites["fai-core"] = {"observed": 1, "different": 2}
        suites["fai-driver"] = {"counterpart": 2}
        suites["fai-fmt::format"] = {"partial": 1}
        suites["fai-tests::reuse"] = {"observed": 3, "different": 1}
        self.assertEqual(report.grouped_results(suites), {
            "Compiler libraries": {"observed": 5, "counterpart": 3, "different": 2},
            "Driver selections": {"counterpart": 2},
            "Integration tests": {"observed": 3, "partial": 1, "different": 1},
        })

    def test_missing_compiler_library(self):
        suites = {name: {} for name in cases.targets() if name != "fai-types"}
        with self.assertRaisesRegex(ValueError, "incomplete compiler test selection"):
            report.grouped_results(suites)


class IndependentTests(unittest.TestCase):
    def setUp(self):
        suite = "package:" + "a" * 64 + ":M"
        source = {"file": "tests/M.fai", "origin": "user"}
        path = ["group", "π:λ"]
        self.seed = {"schemaVersion": 2, "ok": True, "total": 1, "diagnostics": [],
                     "config": {"seed": 42, "trials": 128, "maxSize": 100},
                     "events": [{"suite": suite, "path": path, "source": source,
                                 "id": json.dumps([source, suite, "tests", path]),
                                  "status": "passed", "kind": "test"}]}
        self.candidate = {"schemaVersion": 1, "ok": True, **self.seed["config"],
                          "compilation": {"schemaVersion": 1, "ok": True, "retained": 151234, "work": {"evictions": 0},
                                          "diagnostics": [], "objects": []},
                          "results": [{"status": "passed", "kind": "case", "path": "tests/M.fai",
                                       "subject": "M.tests", "id": "5:group3:π:λ",
                                       "name": "π:λ", "code": ""}]}

    def test_group_name_and_multibyte_leaf_are_compared(self):
        expected = verify.seed_cases(self.seed)
        self.assertEqual(expected, {("M", "5:group3:π:λ", "π:λ")})
        verify.candidate_cases(self.candidate, expected)

    def test_group_renamed(self):
        self.candidate["results"][0]["id"] = "5:other3:π:λ"
        with self.assertRaisesRegex(ValueError, "identities"):
            verify.candidate_cases(self.candidate, verify.seed_cases(self.seed))

    def test_eviction_during_a_successful_compiler_suite_is_visible(self):
        self.candidate["compilation"]["work"]["evictions"] = 1
        with self.assertRaisesRegex(ValueError, "bounded working set"):
            verify.candidate_cases(self.candidate, verify.seed_cases(self.seed))

    def test_test_suite_cannot_disable_the_memo_limit(self):
        self.candidate["compilation"]["retained"] = 196609
        with self.assertRaisesRegex(ValueError, "bounded working set"):
            verify.candidate_cases(self.candidate, verify.seed_cases(self.seed))

    def test_missing_package_identity(self):
        self.seed["events"][0]["suite"] = "M"
        with self.assertRaisesRegex(ValueError, "invalid seed"):
            verify.seed_cases(self.seed)

    def test_different_source_cannot_share_a_module(self):
        self.seed["events"][0]["source"]["file"] = "tests/Other.fai"
        with self.assertRaisesRegex(ValueError, "disagrees"):
            verify.seed_cases(self.seed)

    def test_validate_group_path_against_seed_id(self):
        self.seed["events"][0]["path"][0] = "renamed"
        with self.assertRaisesRegex(ValueError, "disagrees"):
            verify.seed_cases(self.seed)

    def test_reject_a_second_package_or_role(self):
        other = deepcopy(self.seed["events"][0])
        other["suite"] = "package:" + "b" * 64 + ":M"
        other["path"] = ["different"]
        other["id"] = json.dumps([other["source"], other["suite"], "tests", other["path"]])
        self.seed["events"].append(other)
        self.seed["total"] = 2
        with self.assertRaisesRegex(ValueError, "one compiler test package"):
            verify.seed_cases(self.seed)

    def test_omitted_case(self):
        self.candidate["results"].clear()
        with self.assertRaisesRegex(ValueError, "identities"):
            verify.candidate_cases(self.candidate, verify.seed_cases(self.seed))

    def test_duplicate_seed_case(self):
        self.seed["events"] *= 2
        self.seed["total"] = 2
        with self.assertRaisesRegex(ValueError, "duplicate"):
            verify.seed_cases(self.seed)

    def test_skipped_candidate(self):
        self.candidate["results"][0]["status"] = "skipped"
        with self.assertRaisesRegex(ValueError, "failed"):
            verify.candidate_cases(self.candidate, verify.seed_cases(self.seed))

    def test_every_cold_test_has_its_own_directory(self):
        """The revision named warm also needs a fresh control workspace."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "compiler/src"
            src.mkdir(parents=True)
            (src / "CompilerCommand.fai").write_text('["identify"] -> Ok Identify')
            (root / "compiler/tests").mkdir()
            (root / "compiler/tests/CompilerCommandTests.fai").touch()
            inputs = rebuild.Inputs(src, {}, root, {}, root / "adapter", None)
            def result(inference):
                changed = "disabled" in (root / "tests/source/CompilerCommand.fai").read_text()
                return {"ok": not changed, "compilation": {"work": {"executions": inference,
                                                                     "inference": inference}},
                        "results": [{"name": "identify the compiler",
                                     "code": "FAI6009" if changed else ""}]}
            def session(_tools, path):
                from contextlib import nullcontext
                path.mkdir()
                return nullcontext()
            def cold(command, **_):
                command[5].mkdir()
                return json.dumps(result(1)).encode()
            with patch.object(measure, "workspace_tools", return_value=None), \
                    patch.object(measure.scalar, "session", side_effect=session), \
                    patch.object(measure.scalar, "exchange", side_effect=lambda *_a, **_k: (result(
                        int("disabled" in (root / "tests/source/CompilerCommand.fai").read_text())), 0)), \
                    patch.object(measure.services, "worker", side_effect=lambda row: row), \
                    patch.object(measure.services, "semantic", return_value={}), \
                    patch.object(measure.subprocess, "check_output", side_effect=cold):
                rows = measure.replay_tests(root, inputs, root / "exe", root / "tests")
            self.assertEqual(set(rows), {"initial", "warm", "changed", "repair"})


class CostTests(unittest.TestCase):
    def setUp(self):
        self.baseline = {"sources": {}, "sdk": "kit", "adapter": "a", "producer": "p", "linker": {},
                         "mode": "default", "output": {"diagnostics": [], "signatures": "t", "locals": "l",
                         "objects": {"M.f": {"instructions": "before", "abi": {"name": "entry_p"}}},
                         "executable": "default"}}
        self.control = deepcopy(self.baseline)
        self.control["output"]["executable"] = "control"
        self.control["mode"] = "no-spread"
        self.fn = self.control["output"]["objects"]["M.f"]
        self.fn["instructions"] = "after"
        self.fn["abi"]["name"] = "entry_v"

    def test_changed_integer_state_result(self):
        self.assertEqual(measure.activated(self.baseline, self.control, "no-spread")["changed"], ["M.f"])

    def test_control_must_disable_mechanism(self):
        self.fn["abi"]["name"] = "entry_p"
        with self.assertRaisesRegex(ValueError, "integer/state"):
            measure.activated(self.baseline, self.control, "no-spread")

    def rotations(self, supplied, cost):
        def entry(arity):
            return {"entry": {"params": ["i64"] * (arity + int(supplied))}}
        return {"native": {"Dict.balance": entry(4), "Set.balance": entry(3)},
                "signatures": "t", "locals": "l", "counters": {"allocations": cost}}

    def test_both_tree_shapes_recycle_the_rotated_children(self):
        verify.controls("TreeRotations", self.rotations(True, 3148), self.rotations(False, 9706))

    def test_receiving_a_token_without_recycling_the_children_fails(self):
        with self.assertRaisesRegex(ValueError, "projected nodes"):
            verify.controls("TreeRotations", self.rotations(True, 5654), self.rotations(False, 9706))

    def test_tree_storage_must_cross_the_actual_call_boundary(self):
        with self.assertRaisesRegex(ValueError, "caller-provided"):
            verify.controls("TreeRotations", self.rotations(False, 3148), self.rotations(False, 9706))

    def test_count_loop_survives_materializing_its_input(self):
        enabled = {"native": {"Ranges.count$loop$10": {}, "Ranges.length$loop$12": {}},
                   "counters": {"allocations": 400061}, "signatures": "t", "locals": "l"}
        disabled = {**enabled, "native": {"List.map": {}, "List.filter": {}, "List.range": {},
                                           "Ranges.length$loop$12": {}},
                    "counters": {"allocations": 450069}}
        verify.controls("Ranges", enabled, disabled)

    def wide_fields(self):
        def sample(reuse):
            main = {"imports": ["fai_make_data_scalar", "fai_apply_n", "fai_box_float"]}
            read = {"entry": {"params": ["i64"] * (2 if reuse else 1)},
                    "imports": ["fai_marshal_float", "fai_reuse" if reuse else "fai_make_data"]}
            return {"native": {"WideFields.main": main, "WideFields.read": read},
                    "counters": {"allocations": 49}, "signatures": "t", "locals": "l"}
        return sample(True), sample(False)

    def test_wide_constructor_crosses_the_bitmap_boundary(self):
        source = (Path(__file__).resolve().parents[2] / "bootstrap/fixtures/qualification/WideFields.fai").read_text()
        declaration, = (line for line in source.splitlines() if line.startswith("  | Packet Float "))
        self.assertEqual(declaration.split()[2:], ["Float", "'a", *(["Unit"] * 61), "Float", "Float", "'a"])
        verify.controls("WideFields", *self.wide_fields())

    def test_wide_first_class_call_must_reach_apply(self):
        fast, slow = self.wide_fields()
        fast["native"]["WideFields.main"]["imports"].remove("fai_apply_n")
        with self.assertRaisesRegex(ValueError, "first-class"):
            verify.controls("WideFields", fast, slow)

    def test_wide_projection_cannot_box_the_raw_field(self):
        fast, slow = self.wide_fields()
        slow["native"]["WideFields.read"]["imports"].append("fai_box_float")
        with self.assertRaisesRegex(ValueError, "reboxing"):
            verify.controls("WideFields", fast, slow)

    def test_wide_result_control_has_no_reuse_slot(self):
        fast, slow = self.wide_fields()
        slow["native"]["WideFields.read"]["entry"]["params"].append("i64")
        with self.assertRaisesRegex(ValueError, "reuse control"):
            verify.controls("WideFields", fast, slow)

    def owned_results(self):
        def entry(width):
            return {"entry": {"returns": ["i64"] * width, "tail": width > 2}}
        sizes = {"words": 8, "choose": 4, "both": 3, "pair": 2}
        enabled = {"native": {f"OwnedReturns.{k}": entry(n) for k, n in sizes.items()},
                   "counters": {"allocations": 30}, "signatures": "t", "locals": "l"}
        disabled = {**enabled, "native": {key: entry(1) for key in enabled["native"]},
                    "counters": {"allocations": 200030}}
        return enabled, disabled

    def test_direct_owned_group_and_boxed_control(self):
        verify.controls("OwnedReturns", *self.owned_results())

    def test_private_register_group_must_use_the_private_convention(self):
        enabled, disabled = self.owned_results()
        enabled["native"]["OwnedReturns.words"]["entry"]["tail"] = False
        with self.assertRaisesRegex(ValueError, "OwnedReturns.words"):
            verify.controls("OwnedReturns", enabled, disabled)

    def test_unboxed_signature_alone_cannot_prove_payload_elimination(self):
        enabled, disabled = self.owned_results()
        disabled["counters"]["allocations"] = 100030
        with self.assertRaisesRegex(ValueError, "allocation savings"):
            verify.controls("OwnedReturns", enabled, disabled)

    def test_private_edit_must_change_its_emitted_caller(self):
        self.baseline["output"]["objects"]["M.f"]["object"] = "original"
        self.fn["object"] = "updated"
        with self.assertRaisesRegex(ValueError, "unexpected changed objects"):
            verify.changed_definition(self.baseline, self.control, "M.other")

    def test_diagnostic_control_selects_the_written_module_name_once(self):
        path = Path(__file__).resolve().parents[2] / "compiler/src/types/FunctionalQueries.fai"
        source = path.read_bytes()
        old, new = verify.MISSING_EDIT
        self.assertEqual(source.count(old), 1)
        self.assertNotIn(new, source)
        edited = source.replace(old, new)
        self.assertIn(b'missing "FAI2008" ("no module named `" ++ id.scope', edited)
        self.assertIn(new, edited.split(b"let qualifiedIssue ", 1)[1].split(b"\nlocated :", 1)[0])

    def test_source_identical(self):
        self.control["sources"]["M"] = "other"
        with self.assertRaisesRegex(ValueError, "different sources"):
            measure.activated(self.baseline, self.control, "no-spread")

    def test_cannot_skip_analysis(self):
        phases = {key: {"executions": 1} for key in measure.PHASES}
        phases["ownership"]["executions"] = 0
        with self.assertRaisesRegex(ValueError, "skipped"):
            measure.profile_answer({"schemaVersion": 1, "ok": True, "phases": phases}, {})

    def test_saturated_memo_table_cannot_mask_repeated_inference(self):
        with self.assertRaisesRegex(ValueError, "evicted"):
            measure.resident_build(65_536, [{"evictions": 0}, {"evictions": 4_245}])

    def test_a_full_build_must_report_evictions_for_each_stage(self):
        with self.assertRaisesRegex(ValueError, "evicted"):
            measure.resident_build(69_781, [{"evictions": 0}, {"executions": 0}])

    def test_an_uncapped_working_set_is_not_accepted(self):
        with self.assertRaisesRegex(ValueError, "invalid compiler profile state"):
            measure.resident_build(131_073, [{"evictions": 0}])

    def test_retained_compiler_queries_include_the_backend(self):
        measure.resident_build(69_781, [{"evictions": 0}, {"evictions": 0}])

    def test_unknown_counter_output(self):
        with self.assertRaisesRegex(ValueError, "unexpected runtime output"):
            measure.resource_usage(b"fai-peak-rss-kib: 1\nunrelated\nfake\n")

    def test_separate_storage_and_rss(self):
        counters = {"domain": "fai-object-storage-v1", "baselineLiveObjects": 0,
                    "finalLiveObjects": 0, "baselineLiveBytes": 0, "finalLiveBytes": 0}
        text = "fai-peak-rss-kib: 7\nfai-allocation-stats: " + json.dumps(counters)
        self.assertEqual(measure.resource_usage(text.encode()), {"peakRssKiB": 7, "counters": counters})


class ReportTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.reports = self.root / "reports"
        self.reports.mkdir()
        self.run = self.root / "rebuilds" / "run-example"
        self.directory = self.run / "qualification"
        self.directory.mkdir(parents=True)
        generations = {}
        result = {"sources": {}, "sdk": "sdk", "adapter": "adapter", "linker": {},
                  "mode": "default", "snapshot": {}, "output": {
                      "signatures": "sig", "locals": "bind", "diagnostics": [],
                      "work": "work", "objects": {}, "linkedInputs": [], "executable": "exe"}}
        for name in ("one", "two", "three"):
            path = self.run / name / "generation.json"
            path.parent.mkdir()
            rebuild.write(path, {**result, "producer": name})
            generations[name] = {"report": rebuild.compiler.file_digest(path)}
        record = {"schemaVersion": 1, "directory": self.run.name, "generations": generations}
        rebuild.write(self.run / "rebuild.json", record)
        rebuild.write(self.reports / "self-build-ci.json", record)
        fingerprint = rebuild.digest(record)
        indices = {}
        for name in qualification.PARTS:
            path = self.directory / f"{name}.json"
            group = self.directory / f"{name}-a"
            group.mkdir()
            rebuild.write(group / "result.json", {"value": name})
            rebuild.write(path, {"schemaVersion": 1, "directory": group.name, "part": name,
                                 "inputs": {"rebuild": fingerprint}, "files": rebuild.inventory(group)})
            indices[name] = rebuild.compiler.file_digest(path)
        self.summary = {"schemaVersion": 1, "directory": self.run.name, "rebuild": fingerprint,
                        "checks": indices}
        self.path = self.reports / "qualification-ci.json"
        rebuild.write(self.path, self.summary)

    def test_relocated_observations(self):
        _, _, rows = report.results(self.root, "ci")
        self.assertEqual(rows["controls"], {"value": "controls"})

    def test_missing_group(self):
        del self.summary["checks"]["suites"]
        rebuild.write(self.path, self.summary)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            report.results(self.root, "ci")

    def test_generation_modified_after_publication(self):
        rebuild.write(self.run / "three" / "generation.json", {})
        with self.assertRaisesRegex(ValueError, "generation three changed"):
            report.results(self.root, "ci")

    def test_mixed_measurements(self):
        file = self.directory / "edits.json"
        entry = qualification.read(file)
        entry["inputs"]["rebuild"] = "other"
        rebuild.write(file, entry)
        self.summary["checks"]["edits"] = rebuild.compiler.file_digest(file)
        rebuild.write(self.path, self.summary)
        with self.assertRaisesRegex(ValueError, "different compiler"):
            report.results(self.root, "ci")
