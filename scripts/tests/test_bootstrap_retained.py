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

    def test_a_driver_test_must_fetch_the_named_closure(self):
        self.name = self.row["test"] = "build_tests::jit_compile_applies_a_named_function"
        self.row["lookups"] = {"main": 1}
        with self.assertRaisesRegex(Difference, "requested public closure"):
            self.requests()

    def test_a_jit_program_cannot_replace_a_linked_driver_test(self):
        self.name = self.row["test"] = "build_tests::division_by_zero_aborts_at_runtime"
        with self.assertRaisesRegex(ValueError, "wrong driver"):
            self.requests()

    def test_duplicate_dependency_identities_are_a_failed_worker_inspection(self):
        self.name = self.row["test"] = retained.PACKAGES
        self.data["transport"] = "worker"
        del self.row["lookups"]
        self.row["dependencyModules"] = [2, 1]
        with self.assertRaisesRegex(Difference, "distinct dependency"):
            self.requests()

    def test_a_linked_test_uses_the_executable_digest(self):
        del self.row["lookups"]
        self.row["built"] = True
        self.data["transport"] = "native"
        requests, names = self.requests()
        [key] = requests
        self.assertEqual(names[key], {"M.main"})
        replay = {**self.row, "image": "a" * 64}
        images = {key: {"image": "b" * 64, "native": {"program": "a" * 64}}}
        retained.paired({self.name: [self.row]}, {self.name: [replay]}, images)
        replay["image"] = images[key]["image"]
        with self.assertRaisesRegex(Difference, "applied closures"):
            retained.paired({self.name: [self.row]}, {self.name: [replay]}, images)

    def test_a_native_result_must_have_a_real_artifact(self):
        self.data["transport"] = "native"
        self.row["built"] = False
        del self.row["lookups"]
        with self.assertRaisesRegex(ValueError, "unsuccessful native build"):
            self.requests()

    def test_a_closure_lookup_does_not_prove_a_serialized_worker_ran(self):
        self.data["transport"] = "worker"
        with self.assertRaisesRegex(ValueError, "closure lookup"):
            self.requests()

    def test_a_worker_must_exit_successfully(self):
        self.data["transport"] = "worker"
        self.row["exit"] = 70
        del self.row["lookups"]
        with self.assertRaisesRegex(ValueError, "entry invocation"):
            self.requests()

    def serialized(self, test):
        self.name = test
        self.data["transport"] = "worker"
        del self.row["lookups"]
        self.row.update(test=test, exit=0)
        self.row["entries"] = [
            {"id": {"module": n.split(".")[0], "name": n.split(".")[1]}, "entry_borrowed": list(v)}
            for n, v in retained.MASKS[test].items()
        ]

    def test_a_worker_must_check_every_named_entry(self):
        self.serialized("byte_spans::byte_span_borrowing_survives_worker_serialization")
        self.assertEqual(next(iter(self.requests()[1].values())), {"M.main", "Bytes.testAll", "Bytes.testSpan"})
        self.row["entries"].pop()
        with self.assertRaisesRegex(Difference, "worker borrow signatures"):
            self.requests()

    def test_a_scalar_cannot_be_reported_as_an_extra_loan(self):
        self.serialized("text_slicing::slice_borrowing_survives_worker_serialization")
        self.row["entries"][0]["entry_borrowed"][2] = True
        with self.assertRaisesRegex(Difference, "worker borrow signatures"):
            self.requests()

    def test_inspection_of_the_mutual_wrapper_does_not_claim_execution(self):
        self.serialized(retained.MEMBER)
        with self.assertRaisesRegex(ValueError, "inspection-only"):
            self.requests()

    def test_the_wire_fault_cannot_be_replaced_by_an_ordinary_jit_trap(self):
        self.name = "bytes_faults::full_width_negative_byte_index_survives_worker_transport"
        self.row.update(test=self.name, fault=True)
        del self.row["lookups"]
        with self.assertRaisesRegex(ValueError, "fault worker"):
            self.requests()

    def test_an_intended_trap_requires_the_worker_receipt(self):
        self.name = "array_repeat::full_width_repeat_count_checks_the_allocation_limit"
        self.row.update(test=self.name, lookups={"factory": 1})
        with self.assertRaisesRegex(ValueError, "fault worker"):
            self.requests()

    def test_a_program_cannot_switch_execution_modes_after_compilation(self):
        self.data["transport"] = "native"
        self.row.update(built=True)
        del self.row["lookups"]
        key = rebuild.digest(self.data)
        with self.assertRaisesRegex(ValueError, "execution path"):
            retained.paired({self.name: [self.row]}, {self.name: [self.replay]}, {key: {"image": "1" * 64}})

    def test_a_single_header_window_cannot_replace_the_two_sizes(self):
        self.name = "perceus_storage::retained_mapped_headers_release_all_mappings"
        self.row.update(test=self.name, lookups={"headerStorage": 1})
        with self.assertRaisesRegex(Difference, "short and long"):
            self.requests()

    def test_runtime_only_allocation_cannot_replace_the_compiled_factory(self):
        self.name = "perceus_storage::fixed_concurrency_keeps_mapping_retention_bounded"
        self.row.update(test=self.name, scope="Transfer")
        with self.assertRaisesRegex(Difference, "compiled array factory"):
            self.requests()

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
                command.return_value.stderr = b"negative peer control\n"
                command.return_value.returncode = 0
                retained.invoke("/binary", self.name, output / "reference.log")
                args = command.call_args
                self.assertEqual((output / "reference.stderr").read_bytes(), b"negative peer control\n")
                self.assertEqual((output / "reference.log").read_bytes(), self.log())
                self.assertEqual(args.args[0], ["/binary", "--exact", self.name, "--test-threads=1", "--show-output"])
                self.assertEqual(args.kwargs["env"]["PROPTEST_RNG_SEED"], "42")
                self.assertNotIn("PROPTEST_CASES", args.kwargs["env"])
                self.assertNotIn("FAI_RETAINED_IMAGES", args.kwargs["env"])

    def test_stable_ports_are_confined_to_an_unshared_network(self):
        env = {}
        command = retained.loopback(["/test", "--exact", "http::example"], "/images", env)
        self.assertIn("--unshare-all", command)
        self.assertIn("--disable-userns", command)
        self.assertNotIn("--share-net", command)
        self.assertEqual(env["FAI_RETAINED_IMAGES"], "/images")
        self.assertEqual(command[-3:], ["/tests/suite", "--exact", "http::example"])

    def test_repeated_trust_and_server_fields_use_one_disposable_identity(self):
        cert = "-----BEGIN CERTIFICATE-----\nYQ==\n-----END CERTIFICATE-----\n"
        key = "-----BEGIN PRIVATE KEY-----\nYg==\n-----END PRIVATE KEY-----\n"
        self.data["files"]["M.fai"] = json.dumps([cert, key, cert])
        self.assertEqual(json.loads(retained.loopback_pair([self.row])), [cert, key])
        self.data["files"]["M.fai"] += json.dumps(cert.replace("YQ", "Yw"))
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            retained.loopback_pair([self.row])


class WorkerBorrowTests(unittest.TestCase):
    def setUp(self):
        self.shape = {"reuse": None, "arguments": ["int", "word"], "result": "option", "borrowed": [False, True]}
        self.entry = {"parameters": [0, 1], "signature": self.shape, "tree": 1, "cursors": [1, 7, 9],
                      "loans": [1, 7, 9], "blocks": [{"exit": ["recur", [0, 7]]}, {"exit": ["recur", [0, 9]]}]}
        self.definition = {"id": ["Main", "find"], "entry": self.entry}
        self.name = "Main.find"
        self.signature = {"name": space.symbol(self.name).removesuffix("closure") + "ib_n",
                          "params": ["i64", "i64"], "returns": ["i64"]}
        self.ops = [{"call": ["fai_data_peek", [1, i]]} for i in (0, 3)]
        self.unit = {"target": "x86_64-unknown-linux-gnu",
                     "functions": [{"signature": self.signature, "export": True, "blocks": [{"ops": self.ops}]}]}

    def verify(self):
        facts = {"definition": self.definition, "owned": rebuild.digest(self.definition)}
        retained.check_worker_entry(self.name, self.unit, facts, [False, True], tree=True)

    def test_serialized_search_borrows_both_descendants(self):
        self.verify()

    def test_ownership_cannot_be_inferred_from_the_function_name_alone(self):
        self.entry["loans"].pop()
        with self.assertRaisesRegex(ValueError, "borrow both descendants"):
            self.verify()

    def test_runtime_argument_slots_do_not_identify_their_loans(self):
        self.signature["name"] = self.signature["name"].replace("_ib_n", "_iv_n")
        with self.assertRaisesRegex(ValueError, "lost a loan"):
            self.verify()

    def test_missing_descendant_read_is_rejected(self):
        self.ops.pop()
        with self.assertRaisesRegex(ValueError, "borrow both descendants"):
            self.verify()

    def test_two_back_edges_cannot_cover_the_same_child(self):
        self.entry["blocks"][1]["exit"][1][1] = 7
        with self.assertRaisesRegex(ValueError, "borrow both descendants"):
            self.verify()

    def test_the_ownership_snapshot_must_belong_to_that_worker(self):
        with self.assertRaisesRegex(Difference, "serialized ownership"):
            retained.check_worker_entry(self.name, self.unit, {"definition": self.definition, "owned": "0" * 64},
                                        [False, True], tree=True)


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
        self.row = {"test": self.name, "input": {}, "lookups": {"choose": 1}}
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

    def site(self, source):
        path = "crates/fai-tests/bootstrap/../tests/shared_int_boxes.rs"
        raw = self.raw.replace(b"shared_int_boxes.rs:", f"{path}:2:5:".encode())
        return retained.allocation_site(self.name, raw, {"shared_int_boxes": source})

    def test_correct_failing_allocation_site(self):
        source = ('fn an_untaken_branch_does_not_allocate_its_integer_box() {\n'
                  '    assert_eq!(allocations, 1, "only the selected tuple is constructed");\n}\n')
        self.assertEqual(self.site(source)["line"], 2)

    def test_wrong_allocation_owner(self):
        with self.assertRaisesRegex(Difference, "allocation assertion owner"):
            self.site('fn other() {\n    assert_eq!(allocations, 1, "only the selected tuple is constructed");')

    def test_wrong_allocation_expression(self):
        with self.assertRaisesRegex(Difference, "allocation predicate"):
            self.site('fn an_untaken_branch_does_not_allocate_its_integer_box() {\n    assert_eq!(value, 1);')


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


class LinkedImageTests(unittest.TestCase):
    def setUp(self):
        self.batches = {"$launcher": {"functions": ["start"]}, "M.main": {"functions": ["entry"]}}
        hashes = [hashlib.sha256(intrinsics.encode(batch)).hexdigest() for batch in self.batches.values()]
        self.native = {"batches": "c" * 64, "program": "d" * 64, "objects": {h: "e" * 64 for h in hashes}}

    def test_every_object_request_has_a_linked_digest(self):
        retained.verify_link(self.native, self.batches)

    def test_an_unlinked_batch_cannot_witness_an_execution(self):
        with self.assertRaisesRegex(ValueError, "missing native link"):
            retained.verify_link({"batches": "c" * 64}, self.batches)

    def test_a_different_entry_cannot_use_the_same_object_receipt(self):
        self.batches["M.main"]["functions"] = ["other"]
        with self.assertRaisesRegex(Difference, "linked object requests"):
            retained.verify_link(self.native, self.batches)

    def test_an_unaccounted_object_is_rejected(self):
        self.native["objects"]["9" * 64] = "f" * 64
        with self.assertRaisesRegex(Difference, "linked object requests"):
            retained.verify_link(self.native, self.batches)

    def test_the_executable_digest_cannot_be_a_filename(self):
        self.native["program"] = "program"
        with self.assertRaisesRegex(ValueError, "invalid native executable"):
            retained.verify_link(self.native, self.batches)

    def test_each_object_must_have_a_valid_digest(self):
        self.native["objects"][next(iter(self.native["objects"]))] = ""
        with self.assertRaisesRegex(ValueError, "object digest"):
            retained.verify_link(self.native, self.batches)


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
