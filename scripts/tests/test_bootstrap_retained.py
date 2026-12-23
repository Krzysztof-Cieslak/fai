"""Require receipts for the original test, its exact inputs and every applied Fai image."""

from copy import deepcopy
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_intrinsics as intrinsics
from bootstrap_observations import Difference
import bootstrap_rebuild as rebuild
import bootstrap_retained as retained
import bootstrap_space as space


class InvocationTests(unittest.TestCase):
    def setUp(self):
        self.name = "owned_maps::identity"
        self.standard = {"<std>/core/Prelude.fai": "0" * 64}
        self.data = {"files": {"M.fai": "module M\nlet f x = x\n"}, "focus": "M.fai", "mode": "default",
                     "standard": self.standard}
        self.row = {"test": self.name, "input": self.data, "image": None, "scope": "M", "lookups": {"f": 2}}
        self.key = rebuild.digest(self.data)
        self.replay = deepcopy(self.row)
        self.replay["image"] = "1" * 64

    def log(self):
        return (f"test {self.name} ... ok\n".encode() + retained.MARKER + rebuild.canonical(self.row)
                + b"\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 filtered out;\n")

    def requests(self):
        return retained.inventory({self.name: retained.receipts(self.name, self.log())}, self.standard)

    def pair(self):
        retained.paired({self.name: [self.row]}, {self.name: [self.replay]}, {self.key: {"image": "1" * 64}})

    def test_select_the_actual_closure(self):
        requests, exports = self.requests()
        self.assertEqual(requests, {self.key: self.data})
        self.assertEqual(exports, {self.key: {"M.f"}})
        self.pair()

    def test_a_whole_program_uses_its_own_entry(self):
        del self.row["lookups"]
        self.row["exit"] = 0
        self.assertEqual(self.requests()[1], {self.key: {"M.main"}})

    def test_no_case_passes_without_an_invocation(self):
        with self.assertRaisesRegex(ValueError, "missing test invocation"):
            retained.receipts(self.name, self.log().replace(retained.MARKER, b""))

    def test_an_unrelated_test_cannot_be_in_the_same_process(self):
        with self.assertRaisesRegex(ValueError, "original assertion"):
            retained.receipts(self.name, b"test owned_maps::different ... ok\n" + self.log())

    def test_duplicate_success_is_not_one_assertion(self):
        with self.assertRaisesRegex(ValueError, "original assertion"):
            retained.receipts(self.name, self.log() * 2)

    def test_lookup_from_a_sibling_test_is_rejected(self):
        self.row["test"] = "another"
        with self.assertRaisesRegex(ValueError, "missing test invocation"):
            self.requests()

    def test_no_count_for_an_unused_image(self):
        self.row["lookups"].clear()
        with self.assertRaisesRegex(ValueError, "closure lookup"):
            self.requests()

    def test_boolean_cannot_stand_in_for_a_count(self):
        self.row["lookups"]["f"] = True
        with self.assertRaisesRegex(ValueError, "closure lookup"):
            self.requests()

    def test_wrong_scope_is_rejected(self):
        self.row["scope"] = "Different"
        with self.assertRaisesRegex(ValueError, "entry module"):
            self.requests()

    def test_unrecognized_control_fails_before_compilation(self):
        self.data["mode"] = "unreviewed"
        with self.assertRaisesRegex(ValueError, "program input"):
            self.requests()

    def test_static_control_changes_only_the_mode_and_image_key(self):
        name = "owned_maps::record_update_reuses_uniquely_owned_elements"
        self.row["test"] = name
        inputs, targets, control = retained.programs({name: [self.row]}, self.standard)
        changed = {**self.data, "mode": "no-static"}
        other = rebuild.digest(changed)
        self.assertEqual(inputs, {self.key: self.data, other: changed})
        self.assertEqual(targets[self.key], targets[other])
        self.assertEqual(control[name], [{**self.row, "input": changed}])

    def test_explicit_control_cannot_supply_the_ordinary_capture(self):
        self.data["mode"] = "no-static"
        with self.assertRaisesRegex(ValueError, "program input"):
            self.requests()

    def test_an_unrelated_image_cannot_receive_a_control(self):
        self.assertFalse(retained.controls({self.name: [self.row]}))

    def test_the_result_control_disables_both_aggregate_and_tagged_returns(self):
        self.data["mode"] = "no-scalar-replacement"
        self.assertTrue(self.requests()[0])
        self.data["mode"] = "no-spread"
        with self.assertRaisesRegex(ValueError, "program input"):
            self.requests()

    def test_unlisted_standard_source_cannot_reach_the_compiler(self):
        self.data["standard"] = {**self.standard, "<std>/core/Custom.fai": "a" * 64}
        with self.assertRaisesRegex(Difference, "standard-library sources"):
            self.requests()

    def test_reference_cannot_have_replayed_a_compilation(self):
        self.row["image"] = self.replay["image"]
        with self.assertRaisesRegex(ValueError, "reference test"):
            self.requests()

    def test_different_function_cannot_supply_the_result(self):
        self.replay["lookups"] = {"g": 2}
        with self.assertRaisesRegex(Difference, "applied closures"):
            self.pair()

    def test_a_changed_immutable_input_fails(self):
        self.replay["input"]["files"]["M.fai"] += "// moved\n"
        with self.assertRaisesRegex(Difference, "applied closures"):
            self.pair()

    def test_a_missing_lookup_fails(self):
        self.replay["lookups"]["f"] = 1
        with self.assertRaisesRegex(Difference, "applied closures"):
            self.pair()

    def test_a_silent_fallback_to_rust_fails(self):
        self.replay["image"] = None
        with self.assertRaisesRegex(Difference, "applied closures"):
            self.pair()

    def test_fresh_process_uses_the_original_test_and_fixed_seed(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)
            with patch.dict(retained.os.environ, {"FAI_RETAINED_IMAGES": "/stale", "PROPTEST_CASES": "1"}), \
                    patch.object(retained.subprocess, "run") as command:
                command.return_value.stdout = self.log()
                command.return_value.returncode = 0
                retained.invoke("/binary", self.name, output / "reference.log")
                args = command.call_args
                self.assertEqual(args.args[0], ["/binary", "--exact", self.name, "--test-threads=1", "--show-output"])
                self.assertEqual(args.kwargs["env"]["PROPTEST_RNG_SEED"], "42")
                self.assertNotIn("PROPTEST_CASES", args.kwargs["env"])
                self.assertNotIn("FAI_RETAINED_IMAGES", args.kwargs["env"])


class ControlTests(unittest.TestCase):
    def setUp(self):
        self.name = "allocation_controls::disabling_fusion_materializes_the_same_source_pipeline"
        self.first = {"input": {"mode": "default", "files": {"M.fai": "module M"}},
                      "lookups": {"run": 1}, "test": self.name, "image": "1" * 64}
        self.off = {"input": {**self.first["input"], "mode": "no-fusion"},
                    "lookups": {"run": 1}, "test": self.name, "image": "2" * 64}
        self.restored = deepcopy(self.first)

    def verify(self):
        retained.allocation_controls({self.name: [self.first, self.off, self.restored]})

    def test_control_between_ordinary_invocations(self):
        self.verify()

    def test_wrong_mechanism(self):
        self.off["input"]["mode"] = "no-reuse"
        with self.assertRaisesRegex(Difference, "control inputs"):
            self.verify()

    def test_control_must_have_a_distinct_image(self):
        self.off["image"] = self.first["image"]
        with self.assertRaisesRegex(ValueError, "unchanged control image"):
            self.verify()

    def test_input_edit_does_not_count_as_a_control(self):
        self.off["input"]["files"] = {"M.fai": "module Other"}
        with self.assertRaisesRegex(Difference, "control inputs"):
            self.verify()

    def test_restore_must_use_the_original_image(self):
        self.restored["image"] = self.off["image"]
        with self.assertRaisesRegex(Difference, "restored allocation"):
            self.verify()

    def test_missing_restore_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "incomplete allocation"):
            retained.allocation_controls({self.name: [self.first, self.off]})


class AllocationTests(unittest.TestCase):
    def setUp(self):
        self.name = "shared_int_boxes::an_untaken_branch_does_not_allocate_its_integer_box"
        self.row = {"test": self.name, "lookups": {"choose": 1}}
        self.raw = (f"test {self.name} ... FAILED\nthread '{self.name}' panicked at shared_int_boxes.rs:\n".encode()
                    + b"assertion `left == right` failed: only the selected tuple is constructed\n"
                    + b"  left: 0\n right: 1\n" + retained.MARKER + rebuild.canonical(self.row)
                    + b"\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 filtered out;\n")

    def test_the_original_failed_result_is_required(self):
        self.assertEqual(retained.receipts(self.name, self.raw, difference=True), [self.row])

    def test_the_reference_and_control_must_still_pass(self):
        with self.assertRaisesRegex(ValueError, "original assertion"):
            retained.receipts(self.name, self.raw)

    def test_a_different_allocation_delta_is_not_accepted(self):
        with self.assertRaisesRegex(ValueError, "allocation assertion"):
            retained.receipts(self.name, self.raw.replace(b"left: 0", b"left: 2"), difference=True)

    def test_a_wrong_return_value_cannot_look_like_the_known_difference(self):
        with self.assertRaisesRegex(ValueError, "allocation assertion"):
            retained.receipts(self.name, self.raw.replace(b"only the selected tuple is constructed", b"bad value"),
                              difference=True)

    def test_an_unreviewed_failure_cannot_be_whitelisted_by_output_text(self):
        with self.assertRaisesRegex(ValueError, "unreviewed"):
            retained.receipts("some::other_case", self.raw, difference=True)

    def test_a_panic_does_not_excuse_a_missing_closure_receipt(self):
        with self.assertRaisesRegex(ValueError, "missing test invocation"):
            retained.receipts(self.name, self.raw.replace(retained.MARKER, b""), difference=True)


class LiteralStorageTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.name = "shared_int_boxes::an_untaken_branch_does_not_allocate_its_integer_box"
        self.literal = {"name": "lit_pair", "export": False, "writable": False,
                        "relocations": [], "align": 8,
                        "bytes": list(bytes.fromhex("0000000040000090 0100000000000000 0100000000000000"))}

    def compare(self):
        ordinary = {self.name: [{"input": {"mode": "default"}}]}
        dynamic = retained.controls(ordinary)
        images = {}
        for records, worker, objects in ((ordinary, "a", [self.literal]), (dynamic, "b", [])):
            key = rebuild.digest(records[self.name][0]["input"])
            rebuild.write(self.folder / f"{key}.json", {"units": [{"data": objects}]})
            images[key] = {"order": ["Main.choose"],
                           "exports": {"Main.choose": {"typed": "c" * 64, "worker": worker * 64}}}
        retained.check_static(self.folder, images, ordinary, dynamic)

    def test_immortal_pair_of_tagged_zeroes(self):
        self.compare()

    def test_a_pair_with_a_local_count_cannot_explain_a_permanent_result(self):
        self.literal["bytes"][:8] = (0x9000000000000001).to_bytes(8, "little")
        with self.assertRaisesRegex(Difference, "permanent pair"):
            self.compare()

    def test_an_immortal_pair_with_a_scalar_slot_is_a_different_value(self):
        self.literal["bytes"][6] |= 8
        with self.assertRaisesRegex(Difference, "permanent pair"):
            self.compare()

    def test_permanent_storage_requires_word_alignment(self):
        self.literal["align"] = 1
        with self.assertRaisesRegex(ValueError, "permanent record layout"):
            self.compare()

    def test_a_tagged_one_is_not_a_tagged_zero(self):
        self.literal["bytes"][8] = 3
        with self.assertRaisesRegex(Difference, "permanent pair"):
            self.compare()


class ImageTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.file = Path(temp.name) / "image.json"
        self.export = {"settings": {"pic": False}, "data": [{"name": space.symbol("M.f"),
                                                             "export": True, "writable": False}]}
        self.loop = {"body": ["original"]}
        self.launch = {"data": [{"name": name, "export": True, "writable": False}
                                for name in ("program_entry_cell", "program_builder_cell")],
                       "imports": [{"name": "fai_run_main"}]}
        self.image = {"version": 1, "libraries": [], "arguments": [], "concurrent": False,
                      "entry": "program_entry_cell", "builder": "program_builder_cell",
                      "units": [self.launch, self.export, self.loop]}
        def proof(unit):
            return {"blocks": 2, "owned": "0" * 64, "batch": "1" * 64, "object": "2" * 64,
                    "worker": hashlib.sha256(intrinsics.encode(unit)).hexdigest()}
        self.record = {"order": ["$launcher", "M.f", "M.f$loop$1"],
                       "exports": {"M.f": {**proof(self.export), "typed": "3" * 64,
                                           "generated": {"M.f$loop$1": proof(self.loop)}}}}
        self.save()

    def save(self):
        self.file.write_bytes(intrinsics.encode(self.image))
        self.record["image"] = hashlib.sha256(self.file.read_bytes()).hexdigest()

    def verify(self):
        retained.verify_image(self.record, {"M.f"}, self.file)

    def test_image_and_generated_loop_match(self):
        self.verify()

    def test_corrupted_output_fails(self):
        self.file.write_bytes(self.file.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "image bytes changed"):
            self.verify()

    def test_a_changed_synthesized_loop_with_the_same_name_fails(self):
        self.loop["body"] = ["new"]
        self.save()
        with self.assertRaisesRegex(Difference, "loop digest"):
            self.verify()

    def test_all_generated_loops_are_verified(self):
        self.record["exports"]["M.f"]["generated"].clear()
        with self.assertRaisesRegex(Difference, "loop inventory"):
            self.verify()

    def test_a_changed_launcher_cannot_supply_the_program_entry(self):
        self.image["entry"] = "program_builder_cell"
        self.save()
        with self.assertRaisesRegex(ValueError, "invalid retained image"):
            self.verify()

    def test_a_private_builder_cannot_supply_a_worker(self):
        self.launch["data"][1]["export"] = False
        self.save()
        with self.assertRaisesRegex(Difference, "launcher cells"):
            self.verify()

    def test_a_serial_launcher_cannot_claim_to_run_the_scheduler(self):
        self.image["concurrent"] = True
        self.save()
        with self.assertRaisesRegex(ValueError, "worker scheduling"):
            self.verify()

    def test_a_scheduled_launcher_requires_the_concurrent_runtime(self):
        self.image["concurrent"] = True
        self.launch["imports"][0]["name"] = "fai_run_main_concurrent"
        self.save()
        self.verify()

    def test_a_writable_reference_cannot_be_a_static_closure(self):
        self.export["data"][0]["writable"] = True
        self.save()
        with self.assertRaisesRegex(ValueError, "immutable uniform entry"):
            self.verify()

    def test_an_external_library_changes_the_test_boundary(self):
        self.image["libraries"].append("/foreign")
        self.save()
        with self.assertRaisesRegex(ValueError, "invalid retained image"):
            self.verify()
