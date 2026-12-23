"""An integration test needs an executed assertion, an identified parent or a reviewed exclusion."""

from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cases as cases
from bootstrap_observations import Difference
import bootstrap_perceus as audit
import bootstrap_rebuild as rebuild
import bootstrap_report as report
import bootstrap_retained as retained
import bootstrap_verify as verify


class NativeFaiTests(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.project = self.folder / "native tests"
        self.project.mkdir()
        self.client = self.folder / "private compiler"
        self.command = [self.client, "--no-local", "--no-daemon", "--frozen", "-C", self.project]

    def test_uses_the_just_built_executable_in_a_fresh_directory(self):
        def build(args, **options):
            self.assertTrue(options["check"])
            if args[-1] == "--check":
                self.assertEqual(args, [*self.command, "fmt", "--check"])
            else:
                self.assertEqual(args[:-1], [*self.command, "build", "--bin", "measure", "--out"])
                self.assertTrue(args[-1].is_absolute())
                args[-1].write_bytes(b"fresh")

        def tests(client, project, program):
            self.assertEqual((client, project), (self.client, self.project))
            self.assertEqual(program.read_bytes(), b"fresh")
            return {"measured"}

        with (patch("bootstrap_verify.subprocess.run", side_effect=build) as run,
              patch("bootstrap_verify.run_private_suites", side_effect=tests) as suite,
              redirect_stdout(StringIO())):
            verify.run_perceus(self.client, self.project, self.folder)
        self.assertEqual(run.call_count, 2)
        suite.assert_called_once()
        self.assertFalse(suite.call_args.kwargs["program"].exists())

    def test_success_without_a_new_workload_fails(self):
        (self.folder / "measure").write_bytes(b"stale")
        with patch("bootstrap_verify.subprocess.run"), patch("bootstrap_verify.run_private_suites") as suite:
            with self.assertRaisesRegex(ValueError, "missing or non-regular"):
                verify.run_perceus(self.client, self.project, self.folder)
        suite.assert_not_called()

    def test_failed_build_cannot_start_the_tests(self):
        failure = subprocess.CalledProcessError(1, "build")
        with (patch("bootstrap_verify.subprocess.run", side_effect=[None, failure]),
              patch("bootstrap_verify.run_private_suites") as suite):
            with self.assertRaises(subprocess.CalledProcessError):
                verify.run_perceus(self.client, self.project, self.folder)
        suite.assert_not_called()


class Discovery(unittest.TestCase):
    def setUp(self):
        self.dir = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.images, self.others = [self.dir / f"{target}.txt" for target in audit.TARGETS]
        self.images.write_text("owned_maps::moves: test\nowned_maps::laws::prop: test\n")
        self.others.write_text("reuse::empty: test\n")
        self.sources = ["owned_maps", "reuse"]

    def verify(self):
        return audit.available(self.dir, self.sources)

    def test_include_macro_and_nested_test_names(self):
        self.assertEqual(self.verify()["owned_maps::laws::prop"], "retained_images")

    def test_a_renamed_source_cannot_be_silently_excluded(self):
        self.sources.append("new_target")
        with self.assertRaisesRegex(Difference, "target inventory"):
            self.verify()

    def test_one_module_cannot_appear_in_two_binaries(self):
        self.others.write_text("owned_maps::other: test\n")
        with self.assertRaisesRegex(ValueError, "duplicate integration target"):
            self.verify()

    def test_duplicate_test_is_not_an_extra_observation(self):
        self.others.write_text("reuse::empty: test\n" * 2)
        with self.assertRaisesRegex(ValueError, "duplicate integration target"):
            self.verify()

    def test_a_benchmark_is_not_a_libtest_assertion(self):
        self.others.write_text("reuse::empty: benchmark\n")
        with self.assertRaisesRegex(ValueError, "unknown integration test"):
            self.verify()

    def test_an_imported_driver_test_keeps_its_original_library_identity(self):
        driver = "build_tests::builds_and_runs_native_executable"
        self.images.write_text(self.images.read_text() + driver + ": test\n")
        result = audit.available(self.dir, self.sources, [driver])
        self.assertNotIn(driver, result)
        self.assertEqual(retained.qualified([driver, "owned_maps::moves"]),
                         ["fai-driver::" + driver, "fai-tests::owned_maps::moves"])

    def test_a_missing_driver_test_is_not_part_of_the_integration_exclusions(self):
        with self.assertRaisesRegex(ValueError, "missing driver build tests"):
            audit.available(self.dir, self.sources, ["build_tests::missing"])

    def test_an_unknown_driver_test_needs_a_new_classification(self):
        self.images.write_text(self.images.read_text() + "build_tests::another: test\n")
        with self.assertRaisesRegex(ValueError, "unknown integration test"):
            self.verify()


class Review(unittest.TestCase):
    def setUp(self):
        self.path = Path(self.enterContext(tempfile.TemporaryDirectory())) / "review.tsv"
        self.remaining = {"protocol::old"}
        self.header = "Target\tCount\tNames SHA-256\tOutside the ownership comparison\n"
        self.line = f"protocol\t1\t{rebuild.digest(['old'])}\tStatus code syntax\n"
        self.path.write_text(self.header + self.line)

    def test_a_known_exclusion_is_explained(self):
        self.assertEqual(audit.review(self.path, self.remaining), {"protocol": "Status code syntax"})

    def test_a_replacement_with_the_same_count_needs_review(self):
        with self.assertRaisesRegex(Difference, "unreviewed integration tests"):
            audit.review(self.path, {"protocol::buffer_ownership"})

    def test_an_extra_unmapped_case_needs_review(self):
        with self.assertRaisesRegex(Difference, "unreviewed integration targets"):
            audit.review(self.path, self.remaining | {"new::test"})

    def test_removing_an_exclusion_requires_updating_the_inventory(self):
        with self.assertRaisesRegex(ValueError, "unrecognized review entry"):
            audit.review(self.path, set())


class Partition(unittest.TestCase):
    def setUp(self):
        self.images = list(retained.STATIC)
        self.objects = sorted(audit.readers.TOKENS.keys() | audit.readers.ALTERNATIVES.keys())
        self.links = cases.counterparts(audit.compiler.ROOT / "bootstrap" / audit.LINKS)
        self.inventory = {k.removeprefix(audit.PREFIX): "retained_images" for k in self.links}
        self.inventory.update({f"{module}::{name}": "retained_images"
                               for module, (name, _) in retained.WORKERS.items()})
        self.edited = "fai-tests::generated_loop_facts::generated_loop_fact_edits_match_clean_bundles"
        self.rows = {self.edited: "observed"}

    def verify(self):
        return audit.partition(self.inventory, self.rows, self.images, self.objects, [], self.links)

    def test_a_linked_observation_is_counted_once(self):
        labels, private = self.verify()
        self.assertEqual(labels[self.edited.removeprefix(audit.PREFIX)], "observed")
        self.assertNotIn(self.edited.removeprefix(audit.PREFIX), private)
        self.assertEqual(labels[self.objects[0]], "object-difference")
        self.assertEqual(labels[self.images[0]], "image-difference")
        self.assertTrue(private)

    def test_a_default_object_difference_requires_a_named_fai_test(self):
        self.links.pop(audit.PREFIX + self.objects[0])
        with self.assertRaisesRegex(ValueError, "missing Fai counterparts"):
            self.verify()

    def test_a_static_difference_cannot_use_a_different_named_case(self):
        self.links[audit.PREFIX + self.images[0]] = {("NativeLiteralTests", "unrelated")}
        with self.assertRaisesRegex(ValueError, "permanent-data counterpart"):
            self.verify()

    def test_worker_is_counted_only_as_a_worker(self):
        self.images.append("closure_escape::closure_worker")
        with self.assertRaisesRegex(ValueError, "duplicate test"):
            self.verify()

    def test_unrecognized_rust_identity(self):
        self.links["fai-tests::invented::case"] = {("Module", "case")}
        with self.assertRaisesRegex(ValueError, "unknown ownership"):
            self.verify()

    def test_a_partial_query_does_not_qualify(self):
        self.rows[self.edited] = "partial"
        with self.assertRaisesRegex(ValueError, "incomplete test"):
            self.verify()


class Children(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.object(retained, "WORKERS", {"float_layout": ("float_worker", 2)}))
        self.rows = {"float_layout::" + key: [{"worker": "float_layout::float_worker",
                                               "image": "a" * 64, "input": {"source": key}}]
                     for key in ("one", "two")}

    def test_identical_code_still_needs_distinct_inputs(self):
        result = retained.worker_parents(self.rows)
        self.assertEqual(len(set(result["float_layout::float_worker"].values())), 2)

    def test_a_child_marker_cannot_be_dropped(self):
        del self.rows["float_layout::one"][0]["worker"]
        with self.assertRaisesRegex(ValueError, "child process evidence"):
            retained.worker_parents(self.rows)

    def test_the_parent_cannot_serve_as_its_own_worker(self):
        self.rows["float_layout::one"][0]["worker"] = "float_layout::one"
        with self.assertRaisesRegex(ValueError, "child process evidence"):
            retained.worker_parents(self.rows)

    def test_child_requires_a_real_image(self):
        self.rows["float_layout::one"][0]["image"] = None
        with self.assertRaisesRegex(ValueError, "child process evidence"):
            retained.worker_parents(self.rows)

    def test_a_repeated_input_does_not_count_as_another_parent(self):
        self.rows["float_layout::two"] = self.rows["float_layout::one"]
        with self.assertRaisesRegex(ValueError, "missing or repeated"):
            retained.worker_parents(self.rows)


class Measurement(unittest.TestCase):
    def test_two_external_samples(self):
        self.assertEqual(retained.residency("memory_measurements::linked_list",
                                           b"FAI_RETAINED_RSS:[50,60,65,70]\n"), [50, 60, 65, 70])

    def test_peak_cannot_be_below_initial_rss(self):
        with self.assertRaisesRegex(ValueError, "residency"):
            retained.residency("memory_measurements::shared_arrays", b"FAI_RETAINED_RSS:[50,60,20,30]\n")

    def test_floor_case_also_has_to_run(self):
        with self.assertRaisesRegex(ValueError, "residency"):
            retained.residency("memory_measurements::process_floor_does_not_execute_an_infeasible_workload", b"")

    def test_invalid_request_is_not_a_memory_observation(self):
        with self.assertRaisesRegex(ValueError, "unexpected RSS"):
            retained.residency("memory_measurements::invalid_preparation_is_rejected_before_measurement",
                               b"FAI_RETAINED_RSS:[50,60,65,70]\n")

    def test_report_separates_controls_and_ordinary_passes(self):
        targets = dict.fromkeys(audit.CORE, {"observed": 1})
        targets["owned_maps"] = {"image": 3, "image-difference": 1}
        summary = {"cases": 7, "totals": {"observed": 3, "image": 3, "image-difference": 1}, "targets": targets}
        with redirect_stdout(StringIO()) as output:
            report.ownership_coverage({"perceus": summary, "retained": {"contracts": 1, "rssKiB": {}}})
        self.assertIn("| `owned_maps` | 4 | 3 | 1 |", output.getvalue())
