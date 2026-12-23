"""Bootstrap identities are checked independently of the compiler being developed."""

import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap
import bootstrap_corpus
import bootstrap_scalar
import bootstrap_functional
import bootstrap_data
import bootstrap_services


class SeedTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        (self.root / "scripts").mkdir()
        (self.root / "scripts/compiler-inputs.json").write_text(json.dumps({
            "schemaVersion": 1, "files": ["Cargo.lock", "lib.rs"],
            "trees": [], "ignoredDirectories": [], "ignoredSuffixes": [],
        }))
        (self.root / "lib.rs").write_text("fn main() {}")
        (self.root / "Cargo.lock").write_text(
            '[[package]]\nname = "cranelift-codegen"\nversion = "0.132.0"\n')
        (self.root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.96.0"\n')
        self.pin = {"rust": "1.96.0", "cranelift": "0.132.0",
                    "source-id": bootstrap.compiler.source_id(self.root),
                    "lock-sha256": bootstrap.compiler.file_digest(self.root / "Cargo.lock"),
                    "target": "x86_64-unknown-linux-gnu"}

    def test_exact_inputs(self):
        bootstrap.verify_sources(self.root, self.pin)

    def test_unexpected_source_content(self):
        (self.root / "lib.rs").write_text("fn main() { println!(); }")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "input identity"):
            bootstrap.verify_sources(self.root, self.pin)

    def test_unexpected_dependency(self):
        (self.root / "Cargo.lock").write_text("different")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "Cargo.lock"):
            bootstrap.verify_sources(self.root, self.pin)

    def test_mismatched_toolchain(self):
        self.pin["rust"] = "1.95.0"
        with self.assertRaisesRegex(bootstrap.BootstrapError, "Rust version"):
            bootstrap.verify_sources(self.root, self.pin)

    def test_mismatched_backend(self):
        self.pin["cranelift"] = "0.1.0"
        with self.assertRaisesRegex(bootstrap.BootstrapError, "Cranelift"):
            bootstrap.verify_sources(self.root, self.pin)

    def test_binary_probe_checks_actual_source(self):
        info = {"schemaVersion": 1, "sourceId": "stale"}
        with patch("subprocess.check_output", return_value=json.dumps(info)), \
                self.assertRaisesRegex(bootstrap.BootstrapError, "pinned inputs"):
            bootstrap.verify_binary(self.root / "fai", self.pin, "ci")


class SdkTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for path in ("runtime-abi.json", "std/core/Prelude.fai", "lib/libfai_runtime.a"):
            file = self.root / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text("fixture")
        self.metadata = {
            "compiler": {"target": "linux", "profile": "ci", "nativeLibraries": []},
            "schemaVersion": 1, "runtimeAbiVersion": 1, "allocationCounters": True,
            "files": bootstrap.contents(self.root),
        }
        self.identity = self.save()

    def save(self):
        path = self.root / "manifest.json"
        bootstrap.write_json(path, self.metadata)
        return bootstrap.compiler.file_digest(path)

    def test_valid_sdk(self):
        self.assertEqual(bootstrap.validate_sdk(self.root, self.identity, "linux", "ci"),
                         self.metadata)

    def test_foreign_target(self):
        with self.assertRaisesRegex(bootstrap.BootstrapError, "incompatible"):
            bootstrap.validate_sdk(self.root, self.identity, "other", "ci")

    def test_wrong_abi(self):
        self.metadata["runtimeAbiVersion"] = 2
        with self.assertRaisesRegex(bootstrap.BootstrapError, "incompatible"):
            bootstrap.validate_sdk(self.root, self.save(), "linux", "ci")

    def test_missing_archive(self):
        (self.root / "lib/libfai_runtime.a").unlink()
        with self.assertRaisesRegex(bootstrap.BootstrapError, "checksums"):
            bootstrap.validate_sdk(self.root, self.identity, "linux", "ci")

    def test_unsigned_library_source(self):
        (self.root / "std/Fake.fai").write_text("module Fake")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "checksums"):
            bootstrap.validate_sdk(self.root, self.identity, "linux", "ci")

    def test_rewritten_manifest(self):
        self.metadata["nativeFlags"] = ["-lm"]
        self.save()
        with self.assertRaisesRegex(bootstrap.BootstrapError, "identity"):
            bootstrap.validate_sdk(self.root, self.identity, "linux", "ci")

    def test_symlink_with_identical_content(self):
        path = self.root / "std/core/Prelude.fai"
        path.unlink()
        path.symlink_to(self.root / "runtime-abi.json")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "symlink"):
            bootstrap.validate_sdk(self.root, self.identity, "linux", "ci")


class CorpusTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.left = self.root / "reference"
        self.right = self.root / "candidate"
        self.row = {"path": "lib/Unicode.fai", "sha256": "a" * 64,
                    "observation": {"tokens": [["String", 4, 11]]}}
        self.write(self.left, [self.row])

    def write(self, target, rows):
        header = {"schemaVersion": 1, "compiler": target.name}
        target.write_text("".join(json.dumps(x) + "\n" for x in [header, *rows]))

    def test_different_producers_same_result(self):
        self.write(self.right, [self.row])
        self.assertEqual(bootstrap_corpus.compare(self.left, self.right), 1)

    def test_located_token_mismatch(self):
        self.row["observation"]["tokens"][0][2] = 10
        self.write(self.right, [self.row])
        with self.assertRaisesRegex(ValueError, r"lib/Unicode.fai.*tokens\[0\]\[2\]"):
            bootstrap_corpus.compare(self.left, self.right)

    def test_mismatched_source(self):
        self.write(self.right, [{**self.row, "sha256": "b" * 64}])
        with self.assertRaisesRegex(ValueError, "sha256"):
            bootstrap_corpus.compare(self.left, self.right)

    def test_duplicate_input(self):
        self.write(self.right, [self.row] * 2)
        with self.assertRaisesRegex(ValueError, "unique"):
            bootstrap_corpus.compare(self.left, self.right)

    def test_missing_observations(self):
        self.write(self.right, [])
        with self.assertRaisesRegex(ValueError, "empty"):
            bootstrap_corpus.compare(self.left, self.right)

    def test_distinguish_false_from_zero(self):
        self.assertIsNotNone(bootstrap_corpus.difference(False, 0))

    def test_utf8_discovery(self):
        for name in ("β.fai", "a b.fai"):
            (self.root / name).touch()
        with patch("subprocess.check_output", return_value="β.fai\0a b.fai\0".encode()):
            self.assertEqual(bootstrap_corpus.discover(self.root), ["a b.fai", "β.fai"])

    def test_generated_corpus_is_repeatable(self):
        cases = list(bootstrap_corpus.generated_sources())
        self.assertEqual(cases, list(bootstrap_corpus.generated_sources()))
        self.assertIn("", cases)
        self.assertTrue(any(len(case) > 10000 for case in cases))

    def test_candidate_failure_is_located(self):
        def fail(command, **kwargs):
            kwargs["stdout"].write(b'{"schemaVersion":1,"compiler":"fai-boot"}\n'
                                   b'{"path":"file.fai","error":"invalid UTF-8"}\n')
        with patch("subprocess.run", side_effect=fail), self.assertRaisesRegex(
                ValueError, "file.fai: invalid UTF-8"):
            bootstrap_corpus.run_candidate(self.root, "candidate", ["file.fai"], self.right)

    def test_incomplete_batch_is_rejected(self):
        def truncated(command, **kwargs):
            kwargs["stdout"].write(b'{"schemaVersion":1,"compiler":"fai-boot"}\n')
        with patch("subprocess.run", side_effect=truncated), self.assertRaises(ValueError):
            bootstrap_corpus.run_candidate(self.root, "candidate", ["file.fai"], self.right)


class ControlTests(unittest.TestCase):
    def setUp(self):
        self.rows = []
        for case, control in [("UniqueList", "no-reuse"), ("SharedList", "no-reuse"),
                              ("Scalars", "no-scalar-replacement"), ("Fusion", "no-fusion")]:
            for mode in ("enabled", control, "restored"):
                self.rows.append({"case": case, "mode": mode, "input": 8,
                                  "source": "fixture", "answer": 42,
                                  "allocations": 50 if mode == control else 0})

    def test_same_source_controls(self):
        bootstrap.validate_controls(self.rows)

    def test_disabled_control_must_change_allocations(self):
        self.rows[1]["allocations"] = 0
        with self.assertRaisesRegex(bootstrap.BootstrapError, "savings"):
            bootstrap.validate_controls(self.rows)

    def test_enabled_control_must_be_restored(self):
        self.rows[2]["allocations"] = 50
        with self.assertRaisesRegex(bootstrap.BootstrapError, "unstable"):
            bootstrap.validate_controls(self.rows)

    def test_source_changes_are_rejected(self):
        self.rows[1]["source"] = "different"
        with self.assertRaisesRegex(bootstrap.BootstrapError, "source"):
            bootstrap.validate_controls(self.rows)

    def test_missing_control(self):
        with self.assertRaisesRegex(bootstrap.BootstrapError, "incomplete"):
            bootstrap.validate_controls(self.rows[1:])


class ScalarEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.row = {"schemaVersion": 1, "ok": True, "diagnostics": [],
                    "objects": [], "signatures": {"Probe.probe": "Int -> Int"}, "program": None}

    def test_error_status_without_diagnostic(self):
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            bootstrap_scalar.validated({**self.row, "ok": False})

    def test_error_published_a_program(self):
        with self.assertRaisesRegex(ValueError, "published"):
            bootstrap_scalar.validated({**self.row, "ok": False, "diagnostics": ["error"],
                                        "program": "old"})

    def test_obsolete_signature(self):
        with self.assertRaisesRegex(ValueError, "diverged"):
            bootstrap_scalar.same_revision(self.row, {**self.row, "signatures": {}})

    def test_obsolete_object_content(self):
        with tempfile.TemporaryDirectory() as temp:
            def result(name):
                path = Path(temp) / name
                path.write_bytes(name.encode())
                return {**self.row, "objects": [{"name": "probe", "key": "same", "object": path}]}

            with self.assertRaisesRegex(ValueError, "diverged"):
                bootstrap_scalar.same_revision(result("left"), result("right"))

    def test_dependencies_grow_despite_equal_execution_counts(self):
        def cases(edges):
            work = dict(executions=18, edges=edges, inference=1, borrow=1, objects=1, events=[])
            return {n: {"work": work} for n in ("warm", "body", "comment", "loan", "revert")}

        with self.assertRaisesRegex(ValueError, "edges grew"):
            bootstrap_scalar.compare_work(cases(28), cases(100))

    def test_leaking_scalar_program(self):
        report = {"domain": "fai-object-storage-v1", "baselineLiveObjects": 0, "finalLiveObjects": 1}
        with self.assertRaisesRegex(ValueError, "unbalanced"):
            bootstrap_scalar.allocation_report(b"fai-allocation-stats: " + json.dumps(report).encode())

    def test_missing_allocation_window(self):
        with self.assertRaisesRegex(ValueError, "allocation window"):
            bootstrap_scalar.allocation_report(b"")


class BorrowControls(unittest.TestCase):
    def setUp(self):
        def facts(borrow):
            return {"ownership": {"Cells.incrementLeft": [{"borrowed": [borrow]}],
                                  "Cells.left": [{"borrowed": [False]}]}}
        self.runs = {"default": facts(True), "no-borrow": facts(False)}

    def test_arithmetic_borrows_while_a_matched_return_transfers(self):
        bootstrap_functional.borrow_controls(self.runs)

    def test_a_direct_return_needs_ownership(self):
        self.runs["default"]["ownership"]["Cells.left"][0]["borrowed"] = [True]
        with self.assertRaisesRegex(ValueError, "transfer"):
            bootstrap_functional.borrow_controls(self.runs)

    def test_the_control_must_disable_borrowing(self):
        self.runs["no-borrow"] = self.runs["default"]
        with self.assertRaisesRegex(ValueError, "no-borrow"):
            bootstrap_functional.borrow_controls(self.runs)


class ClosureControls(unittest.TestCase):
    def setUp(self):
        self.runs = {
            "default": {"counters": {"partialAllocations": 1, "closureAllocations": 1}},
            "no-stack": {"counters": {"partialAllocations": 2, "closureAllocations": 3}},
        }

    def test_escaping_prefix_and_closure_are_owned(self):
        bootstrap_functional.closure_controls(self.runs)

    def test_returned_prefix_cannot_borrow_a_dead_frame(self):
        self.runs["default"]["counters"]["partialAllocations"] = 0
        with self.assertRaisesRegex(ValueError, "returned prefix"):
            bootstrap_functional.closure_controls(self.runs)

    def test_local_prefix_stays_on_the_stack(self):
        self.runs["default"]["counters"]["partialAllocations"] = 2
        with self.assertRaisesRegex(ValueError, "returned prefix"):
            bootstrap_functional.closure_controls(self.runs)

    def test_control_must_relocate_both_callbacks(self):
        self.runs["no-stack"]["counters"]["closureAllocations"] = 2
        with self.assertRaisesRegex(ValueError, "local callbacks"):
            bootstrap_functional.closure_controls(self.runs)


class FunctionalEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.reference = {"runtime": "{ console : Console }", "definitions": {
            "M.f": {"type": "'a -> 'a", "names": ["a", "b"], "locals": "'a * 'a"},
        }}
        self.candidate = {"ok": True, "diagnostics": [], "signatures": {"M.f": "'c -> 'c"},
                          "locals": {"M.f": [["b", "'x"], ["a", "'x"]]}}

    def compare(self):
        bootstrap_functional.compare_types(self.reference, self.candidate, {})

    def test_variable_renumbering(self):
        self.compare()

    def test_tuple_binder_retains_its_grouping_and_shared_variables(self):
        self.candidate["locals"]["M.f"][1][1] = "Bool * 'x"
        self.reference["definitions"]["M.f"]["locals"] = "(Bool * 'a) * 'a"
        self.compare()

    def test_nested_record_fields_do_not_group_the_whole_record(self):
        self.candidate["locals"]["M.f"][1][1] = "{ f : 'x -> Int, p : Bool * 'x }"
        self.reference["definitions"]["M.f"]["locals"] = "{ f : 'a -> Int, p : Bool * 'a } * 'a"
        self.compare()

    def test_distinct_signature_variables(self):
        self.candidate["signatures"]["M.f"] = "'c -> 'd"
        with self.assertRaisesRegex(ValueError, "scheme"):
            self.compare()

    def test_local_sharing_must_survive(self):
        self.candidate["locals"]["M.f"][1][1] = "'b"
        with self.assertRaisesRegex(ValueError, "locals"):
            self.compare()

    def test_missing_binder(self):
        self.candidate["locals"]["M.f"].pop()
        with self.assertRaisesRegex(ValueError, "binders"):
            self.compare()

    def test_foreign_qualifier(self):
        self.candidate["signatures"]["M.f"] = "Other.Box"
        self.reference["definitions"]["M.f"]["type"] = "Box"
        with self.assertRaisesRegex(ValueError, "scheme"):
            bootstrap_functional.compare_types(self.reference, self.candidate, {"M": "type Box = | B"})

    def test_ambiguous_nominal_type_names(self):
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            bootstrap_functional.compare_types(self.reference, self.candidate, {
                "M": "type Box = | A", "N": "type Box = | B",
            })

    def test_wrong_closure_offset(self):
        incompatible = {
            "wordBytes": 8, "unit": 1, "compact": {"fields": 8},
            "header": {"rc": 0, "descriptor": 8, "size": 16, "immortal": 1 << 38,
                       "shared": 1 << 39, "stateMask": (1 << 40) - 1},
            "string": {"length": 24, "bytes": 32},
            "closure": {"arity": 32, "captures": 40, "code": 24, "env": 56},
        }
        with self.assertRaisesRegex(ValueError, "closure layout"):
            bootstrap_functional.validate_layout(incompatible)


class DataEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.layout = {
            "wordBytes": 8, "unit": 1, "float": 24, "int": 24,
            "compact": {"fields": 8, "bit": 1 << 63, "countShift": 59,
                        "scalarShift": 51, "tagShift": 40},
            "header": {"rc": 0, "descriptor": 8, "size": 16, "immortal": 1 << 38,
                       "shared": 1 << 39, "stateMask": (1 << 40) - 1},
            "string": {"length": 24, "bytes": 32},
            "array": {"length": 24, "elements": 32},
            "closure": {"arity": 32, "captures": 40, "code": 24, "env": 48},
        }

    def test_private_runtime_layout(self):
        bootstrap_data.validate_layout(self.layout)

    def test_count_mask_cannot_include_a_tag_bit(self):
        self.layout["header"]["stateMask"] |= 1 << 40
        with self.assertRaisesRegex(ValueError, "object or closure layout"):
            bootstrap_data.validate_layout(self.layout)

    def test_check_publication_bit_before_count_updates(self):
        self.layout["header"]["shared"] = 1 << 37
        with self.assertRaisesRegex(ValueError, "object or closure layout"):
            bootstrap_data.validate_layout(self.layout)

    def test_wrong_array_payload_offset(self):
        self.layout["array"]["elements"] = 24
        with self.assertRaisesRegex(ValueError, "array or scalar"):
            bootstrap_data.validate_layout(self.layout)

    def test_wrong_scalar_mask(self):
        self.layout["compact"]["scalarShift"] = 52
        with self.assertRaisesRegex(ValueError, "array or scalar"):
            bootstrap_data.validate_layout(self.layout)

    def test_orphan_loop_fails_before_reference_verification(self):
        data = {"definitions": {"M.f": [], "M.other$loop$2": []}}
        with patch.object(bootstrap_data, "run_json", return_value=data):
            with self.assertRaisesRegex(ValueError, "unknown loop owner"):
                bootstrap_data.audit("compiler", "oracle", "sdk", [], "default", {"M.f"})

    def test_missing_loop_blocks_fail_verification(self):
        data = {"definitions": {"M.f": [{"blocks": [1]}], "M.f$loop$2": [{"blocks": [1, 2]}]}}
        reply = {"schemaVersion": 1, "blocks": 1}
        with patch.object(bootstrap_data, "run_json", side_effect=[data, reply]):
            with self.assertRaisesRegex(ValueError, "incomplete independent"):
                bootstrap_data.audit("compiler", "oracle", "sdk", [], "default", {"M.f"})


class ServiceEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.compilation = {"schemaVersion": 1, "ok": True, "diagnostics": [], "objects": [],
                            "program": None}
        self.case = {"code": "FAI6001", "status": "failed", "kind": "forall",
                     "span": [12, 20], "message": "Succ Zero"}
        self.result = {"schemaVersion": 1, "ok": False, "compilation": self.compilation,
                       "results": [self.case]}
        self.reference = {
            "schemaVersion": 2, "config": {"seed": 1, "trials": 100, "maxSize": 100},
            "total": 1, "ok": False,
            "events": [{"kind": "forall", "ordinal": 0, "status": "failed",
                        "counterexample": "n = Succ Zero"}],
            "diagnostics": [{"severity": "error", "code": "FAI6001",
                             "primary": {"byteStart": 12, "byteEnd": 20}}],
        }

    def test_compiler_fixture_build_has_its_own_timeout(self):
        with patch("bootstrap_native.subprocess.check_output", side_effect=TimeoutError) as command:
            with self.assertRaises(TimeoutError):
                bootstrap_services.build(lambda *_: ["compiler"], Path("driver"), ["entry.fai"], timeout=900)
        command.assert_called_once_with(["compiler", "--", "entry.fai"], timeout=900)

    def test_ordinary_build_retains_its_timeout(self):
        with patch("bootstrap_native.subprocess.check_output", side_effect=TimeoutError) as command:
            with self.assertRaises(TimeoutError):
                bootstrap_services.build(lambda *_: ["compiler"], Path("example"), ["main.fai"])
        command.assert_called_once_with(["compiler", "--", "main.fai"], timeout=150)

    def test_counterexample_matches_unmodified(self):
        self.assertEqual(bootstrap_services.contract_comparison("Tree", self.reference, self.result),
                         [self.case])

    def test_wrong_counterexample_rejected(self):
        self.case["message"] = "Succ (Succ Zero)"
        with self.assertRaisesRegex(ValueError, "shrunk value"):
            bootstrap_services.contract_comparison("Tree", self.reference, self.result)

    def test_wrong_failure_location_rejected(self):
        self.case["span"][0] += 1
        with self.assertRaisesRegex(ValueError, "reference failures"):
            bootstrap_services.contract_comparison("Tree", self.reference, self.result)

    def test_dropped_worker_failure_rejected(self):
        self.result["ok"] = True
        with self.assertRaisesRegex(ValueError, "inconsistent case summary"):
            bootstrap_services.worker(self.result)

    def test_failed_compilation_cannot_start_cases(self):
        self.compilation.update(ok=False, diagnostics=[{"code": "FAI3001"}])
        with self.assertRaisesRegex(ValueError, "executed tests"):
            bootstrap_services.worker(self.result)

    def test_success_requires_both_output_streams(self):
        with self.assertRaisesRegex(ValueError, "execution status"):
            bootstrap_services.worker({"schemaVersion": 1, "ok": True, "compilation": self.compilation,
                                       "stdout": "ok"})

    def test_unreviewed_qualifiers_remain_distinct(self):
        self.assertNotEqual(bootstrap_services.normalized("Client.Option Int"),
                            bootstrap_services.normalized("Prelude.Option Int"))

    def test_effect_tails_keep_their_identity(self):
        left = "(Unit -> Unit / 'e) -> Unit / { Clock | 'e }"
        right = "(Unit -> Unit / 'e) -> Unit / { Clock | 'f }"
        self.assertNotEqual(bootstrap_services.normalized(left), bootstrap_services.normalized(right))

    def test_record_tails_use_the_reference_spelling(self):
        self.assertEqual(bootstrap_services.normalized("{ key : 'a | 'r } -> 'a"),
                         bootstrap_services.normalized("{ key : 'a | _ } -> 'a"))

    def test_lost_result_allocations_rejected(self):
        def run(n):
            return {"counters": {"allocations": n}}
        cases = {
            "Outcomes": {"runs": {"default": run(10), "no-options": run(100010),
                                  "no-results": run(200009)}},
        }
        with self.assertRaisesRegex(ValueError, "result allocations"):
            bootstrap_services.controls(cases)


class OutcomeControls(unittest.TestCase):
    def setUp(self):
        direct = {
            "Outcomes.checked": {"entry": {"name": "checked_z", "returns": ["i64", "i64"]}},
            "Outcomes.lookup": {"entry": {"name": "lookup_n", "returns": ["i64"]}},
        }
        self.runs = {"default": {"native": {}, "counters": {"allocations": 3}},
                     "no-inline": {"native": direct, "counters": {"allocations": 3}}}

    def test_separate_calls_keep_register_returns(self):
        bootstrap_services.outcome_controls(self.runs)

    def test_both_result_registers_are_required(self):
        self.runs["no-inline"]["native"]["Outcomes.checked"]["entry"]["returns"].pop()
        with self.assertRaisesRegex(ValueError, "payload and tag"):
            bootstrap_services.outcome_controls(self.runs)

    def test_boxed_option_is_not_a_niche(self):
        self.runs["no-inline"]["native"]["Outcomes.lookup"]["entry"]["name"] = "lookup_v"
        with self.assertRaisesRegex(ValueError, "niche"):
            bootstrap_services.outcome_controls(self.runs)

    def test_allocating_only_after_inlining_is_rejected(self):
        self.runs["default"]["counters"]["allocations"] += 1
        with self.assertRaisesRegex(ValueError, "allocation behavior"):
            bootstrap_services.outcome_controls(self.runs)


class DictionaryControls(unittest.TestCase):
    def setUp(self):
        def runs(name, closures):
            label = name + ".loop"
            return {
                "default": {"native": {label: {"imports": []}},
                            "counters": {"allocations": 5, "closureAllocations": 0}},
                "no-dictionaries": {"native": {label: {"imports": ["fai_apply_one"]}},
                                    "counters": {"allocations": 5 + closures, "closureAllocations": closures}},
            }
        self.closed = runs("InterfaceDispatch", 0)
        self.captured = runs("CapturedDispatch", 400002)
        for key in ("doubler", "incer", "negator"):
            method = {"bytes": [0, 0, 0, 0, 64, 0, 0, 136] + [0] * 8,
                      "relocations": [[8, "lambda_4_closure"]], "writable": False, "export": False}
            self.closed["no-dictionaries"]["native"]["InterfaceDispatch." + key] = {"methods": [method]}

    def test_both_receiver_kinds_drop_dispatch(self):
        bootstrap_services.dispatch_controls(self.closed, self.captured)

    def test_static_storage_does_not_substitute_for_dispatch_elimination(self):
        self.closed["default"]["native"]["InterfaceDispatch.loop"]["imports"].append("fai_apply_one")
        with self.assertRaisesRegex(ValueError, "retained dispatch"):
            bootstrap_services.dispatch_controls(self.closed, self.captured)

    def test_missing_literal_method(self):
        self.closed["no-dictionaries"]["native"].pop("InterfaceDispatch.incer")
        with self.assertRaisesRegex(ValueError, "permanent"):
            bootstrap_services.dispatch_controls(self.closed, self.captured)

    def test_captured_closure_must_disappear(self):
        self.captured["default"]["counters"]["closureAllocations"] = 1
        with self.assertRaisesRegex(ValueError, "captured choices"):
            bootstrap_services.dispatch_controls(self.closed, self.captured)


class AppliedValueControls(unittest.TestCase):
    def setUp(self):
        prefix = {"bytes": [n for word in (0x4000000000, 0, 48, 0, 1, 7)
                            for n in word.to_bytes(8, "little")],
                  "relocations": [[8, "FAI_PAP_DESC"], [24, "ff_b2208911d031b5a21bce7b25385619cb5e505753beb1daa5dee93aa100140063_closure"]],
                  "writable": False, "export": False}
        self.runs = {
            "default": {"counters": {"allocations": 10, "closureAllocations": 0, "partialAllocations": 0},
                        "native": {"FoldPipeline.run$loop$1": {"imports": []}}},
            "no-inline": {"counters": {"allocations": 1600010, "closureAllocations": 1600000,
                                        "partialAllocations": 0},
                          "native": {"FoldPipeline.transform": {"prefixes": [prefix]}}},
            "no-fusion": {"counters": {"allocations": 800010}},
        }

    def test_no_indirect_callback(self):
        bootstrap_services.applied_values(self.runs)

    def test_remaining_indirect_callback_rejected(self):
        self.runs["default"]["native"]["FoldPipeline.run$loop$1"]["imports"] = ["fai_apply_n"]
        with self.assertRaisesRegex(ValueError, "generated loop"):
            bootstrap_services.applied_values(self.runs)

    def test_remaining_unary_callback_rejected(self):
        self.runs["default"]["native"]["FoldPipeline.run$loop$1"]["imports"] = ["fai_apply_one"]
        with self.assertRaisesRegex(ValueError, "generated loop"):
            bootstrap_services.applied_values(self.runs)

    def test_remaining_direct_helper_rejected(self):
        self.runs["default"]["native"]["FoldPipeline.shift"] = {}
        with self.assertRaisesRegex(ValueError, "generated loop"):
            bootstrap_services.applied_values(self.runs)

    def test_dynamic_partial_application_rejected(self):
        self.runs["no-inline"]["counters"]["partialAllocations"] += 1
        with self.assertRaisesRegex(ValueError, "closures"):
            bootstrap_services.applied_values(self.runs)

    def test_wrong_saved_argument_rejected(self):
        self.runs["no-inline"]["native"]["FoldPipeline.transform"]["prefixes"][0]["bytes"][40] = 5
        with self.assertRaisesRegex(ValueError, "permanent prefix"):
            bootstrap_services.applied_values(self.runs)

    def test_missing_permanent_prefix_rejected(self):
        self.runs["no-inline"]["native"]["FoldPipeline.transform"].clear()
        with self.assertRaisesRegex(ValueError, "permanent prefix"):
            bootstrap_services.applied_values(self.runs)

    def test_unfused_control_must_allocate_the_range(self):
        self.runs["no-fusion"]["counters"]["allocations"] -= 1
        with self.assertRaisesRegex(ValueError, "range producer"):
            bootstrap_services.applied_values(self.runs)
