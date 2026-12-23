"""Per-source reference checks must cover the complete compiler test package."""

from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Event
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_rebuild as rebuild
import bootstrap_verify as verify


class SeedSuites(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.project = self.folder / "compiler"
        (self.project / "tests").mkdir(parents=True)
        for name in ("First", "Second"):
            (self.project / "tests" / f"{name}.fai").write_text(
                f'module {name}\n  Test.property "π:λ" Test.int predicate\n')

    @staticmethod
    def report(path, package="a"):
        suite = "package:" + package * 64 + ":" + Path(path).stem
        source = {"file": path, "origin": "user"}
        names = ["group", "π:λ"]
        counts = dict.fromkeys(("errored", "skipped", "listed", "failed", "crashed", "timedOut",
                                "notRun", "blocked", "filteredOut"), 0)
        config = {"seed": 42, "trials": 128, "maxSize": 100}
        event = {"kind": "test", "status": "passed", "suite": suite, "path": names, "source": source,
                 "location": {"line": 2, "column": 3},
                 "id": json.dumps([source, suite, "tests", names]), **config}
        return {"schemaVersion": 2, "diagnostics": [], "ok": True, "config": config,
                "focused": False, "events": [event], "total": 1, "passed": 1, "notRun": 0, "seed": 42,
                "summary": {**counts, "named": 1, "total": 1, "passed": 1, "examples": 0, "properties": 0}}

    def exercise(self):
        def execute(args, capture_output, timeout):
            self.assertTrue(capture_output)
            self.assertGreater(timeout, 0)
            self.assertEqual(args[:-1], ["fai", "--no-daemon", "--no-local", "--frozen", "--message-format=json",
                                        "-C", self.project, "test", "--deny-focused", "--seed", "42",
                                        "--count", "128", "--max-size", "100"])
            return subprocess.CompletedProcess(args, 0, json.dumps(self.report(args[-1])).encode(), b"")
        with patch("bootstrap_verify.subprocess.run", side_effect=execute):
            expected = verify.run_seed_suites("fai", self.project, self.folder)
        record = json.loads((self.folder / "seed.json").read_bytes())
        return record, expected

    def test_same_leaf_in_two_modules_is_not_coalesced(self):
        record, names = self.exercise()
        self.assertEqual(names, {("First", "5:group3:π:λ", "π:λ"), ("Second", "5:group3:π:λ", "π:λ")})
        self.assertEqual(verify.check_seed_reports(self.project, self.folder, record), names)

    def test_omitted_root(self):
        record, _ = self.exercise()
        del record["reports"]["tests/First.fai"]
        with self.assertRaisesRegex(ValueError, "seed test roots"):
            verify.check_seed_reports(self.project, self.folder, record)

    def test_wrong_source(self):
        record, _ = self.exercise()
        record["reports"]["tests/First.fai"] = record["reports"]["tests/Second.fai"]
        with self.assertRaisesRegex(ValueError, "another source"):
            verify.seed_cases(record)

    def test_different_package_role(self):
        record, _ = self.exercise()
        record["reports"]["tests/First.fai"]["report"] = self.report("tests/First.fai", package="b")
        with self.assertRaisesRegex(ValueError, "package and role"):
            verify.seed_cases(record)

    def test_changed_file_bytes(self):
        record, _ = self.exercise()
        path = self.folder / "seed-reports/First.json"
        path.write_bytes(path.read_bytes() + b"\n")
        with self.assertRaisesRegex(ValueError, "altered"):
            verify.check_seed_reports(self.project, self.folder, record)

    def test_report_for_a_failing_process(self):
        record, _ = self.exercise()
        record["reports"]["tests/First.fai"]["exit"] = 1
        with self.assertRaisesRegex(ValueError, "altered"):
            verify.check_seed_reports(self.project, self.folder, record)

    def test_undisclosed_filter(self):
        record, _ = self.exercise()
        record["reports"]["tests/First.fai"]["report"]["summary"]["filteredOut"] = 1
        with self.assertRaisesRegex(ValueError, "incomplete"):
            verify.seed_cases(record)

    def test_unexpected_child_output(self):
        record, _ = self.exercise()
        (self.folder / "seed-reports/First.stderr").write_text("worker failed")
        with self.assertRaisesRegex(ValueError, "altered"):
            verify.check_seed_reports(self.project, self.folder, record)

    def test_extra_file_cannot_be_reported_as_a_known_root(self):
        record, _ = self.exercise()
        rebuild.write(self.folder / "seed-reports/Unlisted.json", {})
        with self.assertRaisesRegex(ValueError, "output directory"):
            verify.check_seed_reports(self.project, self.folder, record)

    def test_changed_property_settings_for_one_case(self):
        record, _ = self.exercise()
        record["reports"]["tests/Second.fai"]["report"]["events"][0]["trials"] = 1
        with self.assertRaisesRegex(ValueError, "incomplete"):
            verify.seed_cases(record)

    def test_seed_in_header_must_match_each_report(self):
        record, _ = self.exercise()
        record["reports"]["tests/First.fai"]["report"]["seed"] = 99
        with self.assertRaisesRegex(ValueError, "incomplete"):
            verify.seed_cases(record)

    def test_generated_properties_are_identified_by_their_calls(self):
        record, _ = self.exercise()
        (self.project / "tests/Second.fai").write_text('module Second\n  Test.test "π:λ" case\n')
        self.assertEqual(verify.suite_declarations(self.project, record)["properties"], [["First", "π:λ"]])

    def test_a_declaration_missing_from_both_compilers_is_rejected(self):
        record, _ = self.exercise()
        with (self.project / "tests/First.fai").open("a") as stream:
            stream.write('  Test.test "also checked" case\n')
        with self.assertRaisesRegex(ValueError, "unexecuted"):
            verify.suite_declarations(self.project, record)

    def test_a_source_site_may_not_supply_two_tests(self):
        record, _ = self.exercise()
        events = record["reports"]["tests/First.fai"]["report"]["events"]
        events.append(deepcopy(events[0]))
        with self.assertRaisesRegex(ValueError, "repeated"):
            verify.suite_declarations(self.project, record)

    def test_name_at_the_recorded_location_must_match(self):
        record, _ = self.exercise()
        (self.project / "tests/First.fai").write_text('module First\n  Test.test "different" case\n')
        with self.assertRaisesRegex(ValueError, "test name differs"):
            verify.suite_declarations(self.project, record)

    def whole(self):
        row = self.report("tests/First.fai")
        row["events"].extend(self.report("tests/Second.fai")["events"])
        row.update(total=2, passed=2)
        row["summary"].update(total=2, named=2, passed=2)
        return row

    def test_private_compiler_receives_the_complete_frozen_package_once(self):
        reply = subprocess.CompletedProcess([], 0, json.dumps(self.whole()).encode(), b"")
        with patch("bootstrap_verify.subprocess.run", return_value=reply) as run:
            observed = verify.run_private_suites("private", self.project)
        self.assertEqual(len(observed), 2)
        run.assert_called_once_with(
            ["private", "--no-daemon", "--no-local", "--frozen", "--message-format=json",
             "-C", self.project, "test", "--deny-focused", "--seed", "42",
             "--count", "128", "--max-size", "100", "tests"],
            capture_output=True, timeout=7200, env=None)

    def test_passing_private_report_cannot_omit_a_file(self):
        with self.assertRaisesRegex(ValueError, "test roots"):
            verify.private_cases(self.project, self.report("tests/First.fai"))

    def test_passing_private_report_cannot_omit_a_declaration(self):
        with (self.project / "tests/First.fai").open("a") as source:
            source.write('  Test.test "third" body\n')
        with self.assertRaisesRegex(ValueError, "unexecuted"):
            verify.private_cases(self.project, self.whole())

    def test_private_compiler_must_locate_the_test_call(self):
        report = self.whole()
        report["events"][1]["location"]["column"] += 1
        with self.assertRaisesRegex(ValueError, "test site"):
            verify.private_cases(self.project, report)

    def test_private_compiler_cannot_reduce_property_trials(self):
        report = self.whole()
        report["events"][0]["trials"] = 1
        with self.assertRaisesRegex(ValueError, "incomplete"):
            verify.private_cases(self.project, report)

    def test_private_compiler_cannot_report_only_a_focused_selection(self):
        report = self.whole()
        report["focused"] = True
        with self.assertRaisesRegex(ValueError, "incomplete"):
            verify.private_cases(self.project, report)

    def test_private_compiler_cannot_return_success_after_a_worker_error(self):
        report = self.whole()
        report["events"][0]["status"] = "errored"
        reply = subprocess.CompletedProcess([], 0, json.dumps(report).encode(), b"")
        with patch("bootstrap_verify.subprocess.run", return_value=reply):
            with self.assertRaisesRegex(ValueError, "errored"):
                verify.run_private_suites("private", self.project)

    def test_passing_private_report_cannot_mask_process_failure(self):
        reply = subprocess.CompletedProcess([], 1, json.dumps(self.whole()).encode(), b"")
        with patch("bootstrap_verify.subprocess.run", return_value=reply):
            with self.assertRaisesRegex(ValueError, "exit 1"):
                verify.run_private_suites("private", self.project)


class SuiteExecution(unittest.TestCase):
    binaries = {"three": "third", "two": "second", "one": "first"}

    def test_independent_seed_and_one_whole_compiler_at_a_time(self):
        entered, release = Event(), Event()
        observed = []

        def seed(binary, project, folder):
            self.assertEqual((binary, project, folder), ("pinned", "sources", "outputs"))
            entered.set()
            self.assertTrue(release.wait(timeout=10))
            return {"reference"}

        def run(*args):
            self.assertTrue(entered.wait(timeout=10))
            observed.append(args)
            release.set()

        with patch("bootstrap_verify.run_seed_suites", side_effect=seed):
            result = verify.run_suites("pinned", "sources", "outputs", self.binaries, run)
        self.assertEqual(result, {"reference"})
        self.assertEqual(observed, [("one", "first"), ("two", "second"), ("three", "third"),
                                    ("listing", "second", "full-discovery", ("--list",))])

    def test_seed_failure_survives_a_successful_candidate(self):
        with patch("bootstrap_verify.run_seed_suites", side_effect=ValueError("seed error")):
            with self.assertRaisesRegex(ValueError, "seed error"):
                verify.run_suites("pinned", "sources", "outputs", self.binaries, lambda *args: None)

    def test_candidate_failure_survives_a_successful_seed(self):
        def run(*args):
            raise ValueError("candidate error")
        with patch("bootstrap_verify.run_seed_suites", return_value={"reference"}):
            with self.assertRaisesRegex(ValueError, "candidate error"):
                verify.run_suites("pinned", "sources", "outputs", self.binaries, run)

    def test_incomplete_generation_set_does_not_launch_the_seed(self):
        with patch("bootstrap_verify.run_seed_suites") as seed:
            with self.assertRaisesRegex(ValueError, "three compiler generations"):
                verify.run_suites("pinned", "sources", "outputs", {"one": "first"}, self.fail)
            seed.assert_not_called()


class DiscoveryTests(unittest.TestCase):
    def setUp(self):
        self.seed = {"reports": {"tests/First.fai": {"report": {"events": [
            {"ordinal": i, "path": ["group", leaf]} for i, leaf in enumerate(("a", "β"))]}}}}
        self.actual = {"schemaVersion": 1, "ok": True, "focused": False, "filtered": 0,
                       "seed": 42, "trials": 128, "maxSize": 100,
                       "compilation": {"schemaVersion": 1, "ok": True, "retained": 137000,
                                       "work": {"evictions": 0}, "signatures": {}, "locals": {},
                                       "objects": [], "diagnostics": [], "warnings": []},
                       "discoveryUnits": {"First.tests": 95},
                       "results": [{"subject": "First.tests", "suite": "First", "kind": "case",
                                    "names": ["group", leaf], "name": leaf, "ordinal": i,
                                    "path": "/inputs/tests/First.fai", "span": [0, 100], "symbol": "First.tests",
                                    "source": f"First.tests:{i}", "identity": leaf, "id": leaf,
                                    "code": "", "stdout": "", "status": "passed"}
                                   for i, leaf in enumerate(("a", "β"))]}
        self.control = deepcopy(self.actual)
        self.control["discoveryUnits"]["First.tests"] = 120
        for event in self.control["results"]:
            event["status"] = "listed"

    def test_same_names_and_sites_in_a_smaller_image(self):
        verify.suite_order(self.seed, self.actual)
        record = verify.discovery_control(self.actual, self.control)
        self.assertEqual((record["suites"], record["smaller"], record["full"], record["projected"]),
                         (1, 1, 120, 95))

    def test_order_change_keeps_the_ids_but_fails_the_check(self):
        self.actual["results"].reverse()
        with self.assertRaisesRegex(ValueError, "order"):
            verify.suite_order(self.seed, self.actual)

    def test_an_unchanged_name_with_a_different_source_site_fails(self):
        self.control["results"][0]["source"] = "First.tests:5"
        with self.assertRaisesRegex(ValueError, "location"):
            verify.discovery_control(self.actual, self.control)

    def test_a_dropped_warning_fails(self):
        self.control["compilation"]["warnings"] = [{"code": "FAI6011"}]
        with self.assertRaisesRegex(ValueError, "warnings"):
            verify.discovery_control(self.actual, self.control)

    def test_listing_must_not_execute_a_body(self):
        self.control["results"][1]["stdout"] = "case ran"
        with self.assertRaisesRegex(ValueError, "ran a compiler test"):
            verify.discovery_control(self.actual, self.control)

    def test_an_ignored_control_does_not_establish_a_saving(self):
        self.control["discoveryUnits"]["First.tests"] = 95
        with self.assertRaisesRegex(ValueError, "smaller worker"):
            verify.discovery_control(self.actual, self.control)

    def test_a_missing_suite_cannot_be_counted_as_a_smaller_image(self):
        self.actual["discoveryUnits"].clear()
        with self.assertRaisesRegex(ValueError, "discovery units"):
            verify.discovery_control(self.actual, self.control)

    def test_listing_cannot_evict_the_suite_queries(self):
        self.control["compilation"]["work"]["evictions"] = 1
        with self.assertRaisesRegex(ValueError, "evicted"):
            verify.discovery_control(self.actual, self.control)
