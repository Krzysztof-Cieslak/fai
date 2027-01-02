"""Portable compiler inventory, native comparisons and client protocol checks."""

from copy import deepcopy
import io
import json
import os
from pathlib import Path
import queue
import shutil
import sys
import tempfile
from types import SimpleNamespace
import unittest
import zipfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_native as native
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import bootstrap_services as services
import bootstrap_workspace as workspace
import compiler_tests


CI_TARGETS = (
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
)


class DocumentStream(unittest.TestCase):
    def setUp(self):
        self.provider = {"schemaVersion": 1, "progress": ["provider", "a" * 64, None]}
        self.user = {"schemaVersion": 1, "progress": ["user", "b" * 64, {"path": "user"}]}
        self.footer = {"schemaVersion": 1, "ok": True, "documentCount": 2}

    def read(self, *frames):
        return workspace.document_stream(iter(frames).__next__, {"provider", "user"})

    def test_preserve_the_original_order_and_a_retained_document(self):
        result = self.read(self.user, self.provider, self.footer)
        self.assertEqual(result["documents"], [self.user["progress"], self.provider["progress"]])

    def test_one_frame_cannot_represent_two_sources(self):
        with self.assertRaisesRegex(ValueError, "update"):
            self.read(self.user, self.user, self.footer)

    def test_an_omitted_document_fails_even_if_the_footer_count_matches(self):
        with self.assertRaisesRegex(ValueError, "footer"):
            self.read(self.user, {**self.footer, "documentCount": 1})

    def test_a_legacy_response_cannot_complete_a_stream(self):
        with self.assertRaisesRegex(ValueError, "footer"):
            self.read(self.user, self.provider, {**self.footer, "documents": []})

    def test_a_document_must_belong_to_the_request(self):
        self.user["progress"][0] = "extra"
        with self.assertRaisesRegex(ValueError, "update"):
            self.read(self.user, self.provider, self.footer)

    def test_an_incorrect_count_rejects_the_whole_revision(self):
        with self.assertRaisesRegex(ValueError, "footer"):
            self.read(self.user, self.provider, {**self.footer, "documentCount": 3})

    def test_a_progress_frame_cannot_double_as_a_footer(self):
        with self.assertRaisesRegex(ValueError, "update"):
            self.read({**self.user, **self.footer}, self.provider, self.footer)

    def test_a_boolean_is_not_a_document_count(self):
        with self.assertRaisesRegex(ValueError, "footer"):
            workspace.document_stream(lambda: {"documentCount": False}, set())

    def test_the_reader_stops_at_an_oversized_frame(self):
        worker = workspace.Workspace.__new__(workspace.Workspace)
        worker.process = SimpleNamespace(stdout=io.BytesIO(b"abc\nlong\nok\n"))
        worker.replies = queue.Queue()
        with patch.object(workspace, "RESPONSE_LIMIT", 4):
            worker.receive()
        self.assertEqual(worker.replies.get_nowait(), b"abc\n")
        self.assertEqual(worker.replies.get_nowait(), b"long\n")
        self.assertIsNone(worker.replies.get_nowait())
        self.assertEqual(worker.process.stdout.read(), b"ok\n")


class QueryMeasurements(unittest.TestCase):
    stats = "fai-allocation-stats: " + json.dumps({
        "domain": "fai-object-storage-v1", "arrayCopies": 0, "baselineLiveObjects": 4,
        "finalLiveObjects": 4, "baselineLiveBytes": 144, "finalLiveBytes": 144,
    }) + "\n"

    def observation(self, platform, stderr):
        with patch.object(native.sys, "platform", platform), patch.object(native.subprocess, "run") as run:
            run.return_value.stdout = '{"runs":194,"edges":320}\n'
            run.return_value.stderr = stderr
            return native.query_work("program", 64, 5, environment={})

    def test_linux_records_peak_residency(self):
        sample = self.observation("linux", self.stats + "fai-peak-rss-kib: 1032\n")
        self.assertEqual(sample["processPeakRssKiB"], 1032)

    def test_linux_requires_residency(self):
        with self.assertRaisesRegex(ValueError, "unexpected query-work"):
            self.observation("linux", self.stats)

    def test_other_hosts_measure_one_allocation_window(self):
        self.assertIsNone(self.observation("darwin", self.stats)["processPeakRssKiB"])

    def test_repeated_allocation_reports_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "unexpected query-work"):
            self.observation("win32", self.stats + self.stats)

    def syntax(self, **changes):
        def window(args, **options):
            counters = json.loads(self.stats.removeprefix("fai-allocation-stats: "))
            counters["allocations"] = 1
            counters.update(changes.get(args[1], {}))
            return SimpleNamespace(stdout=b"ok\n", stderr=b"fai-allocation-stats: " + json.dumps(counters).encode())

        with patch.object(compiler_tests.subprocess, "run", side_effect=window):
            compiler_tests.syntax_storage("program")

    def test_syntax_allows_rebuilding_the_read_index(self):
        self.syntax(revalidate={"finalLiveObjects": 25, "finalLiveBytes": 948})

    def test_syntax_rejects_rebuilding_a_temporary_list(self):
        with self.assertRaisesRegex(ValueError, "only the result buffer"):
            self.syntax(arena={"allocations": 4098})

    def test_syntax_rejects_a_second_array_on_refresh(self):
        with self.assertRaisesRegex(ValueError, "scan retained"):
            self.syntax(scan={"finalLiveBytes": 16568})

    def test_syntax_rejects_extra_nodes_on_revalidation(self):
        with self.assertRaisesRegex(ValueError, "revalidate retained"):
            self.syntax(revalidate={"finalLiveObjects": 2053})


class NativeObjects(unittest.TestCase):
    def test_release_hosts_build_the_validated_commit_with_a_verified_producer(self):
        workflow = (portable.ROOT / ".github/workflows/release.yml").read_text()
        build = workflow.split("\n  build:\n", 1)[1].split("\n  qualify:\n", 1)[0]
        self.assertIn("matrix: ${{ fromJSON(needs.validate.outputs.matrix) }}", build)
        self.assertIn("ref: ${{ needs.validate.outputs.commit }}", build)
        self.assertLess(build.index("uses: ./.github/actions/producer"),
                        build.index('"scripts/release.py", "pack"'))

    def test_build_only_qualification_requires_the_complete_packaged_matrix(self):
        workflow = (portable.ROOT / ".github/workflows/release.yml").read_text()
        qualify = workflow.split("\n  qualify:\n", 1)[1].split("\n  publish:\n", 1)[0]
        self.assertIn("needs: [validate, build]", qualify)
        self.assertIn("pattern: release-*", qualify)
        self.assertLess(qualify.index("scripts/release.py assemble"), qualify.index("name: verified-matrix"))

    def test_revision_requires_all_changes_to_be_committed(self):
        with (patch.object(rebuild, "history", return_value="a" * 40),
              patch.object(portable.subprocess, "check_output", return_value=b" M compiler/src/Main.fai\0")):
            with self.assertRaisesRegex(ValueError, "clean committed checkout"):
                portable.source_revision(portable.ROOT)

    def test_untracked_compiler_file_cannot_enter_the_recorded_revision(self):
        with (patch.object(rebuild, "history", return_value="a" * 40),
              patch.object(portable.subprocess, "check_output", return_value=b"?? compiler/src/Local.fai\0")):
            with self.assertRaisesRegex(ValueError, "clean committed checkout"):
                portable.source_revision(portable.ROOT)

    def test_workflow_source_must_equal_requested_commit(self):
        with (patch.object(rebuild, "history", return_value="a" * 40),
              patch.object(portable.subprocess, "check_output", return_value=b""),
              patch.dict(os.environ, GITHUB_ACTIONS="true", BOOTSTRAP_REVISION="b" * 40)):
            with self.assertRaisesRegex(ValueError, "differs from requested source"):
                portable.source_revision(portable.ROOT)

    def test_report_matrix_matches_the_release_hosts_except_intel_macos(self):
        self.assertEqual(tuple(portable.targets()), CI_TARGETS)
        self.assertEqual(set(portable.targets()), portable.release_targets().keys() - {"x86_64-apple-darwin"})

    def test_intel_macos_remains_available_for_explicit_native_builds(self):
        self.assertIn("x86_64-apple-darwin", portable.release_targets())
        self.assertNotIn("x86_64-apple-darwin", portable.targets())

    def test_missing_apple_silicon_runner_cannot_shrink_the_matrix(self):
        hosts = dict(portable.release_targets())
        del hosts["aarch64-apple-darwin"]
        with patch.object(portable, "release_targets", return_value=hosts):
            with self.assertRaisesRegex(ValueError, "native CI"):
                portable.targets()

    def test_wrong_native_host_is_rejected(self):
        with patch.object(portable.compiler, "host", return_value=("aarch64-apple-darwin", "")):
            with self.assertRaisesRegex(ValueError, "expected native host"):
                portable.configure("x86_64-apple-darwin")

    def test_machine_code_is_required_for_elf(self):
        elf = b"\x7fELF\x02\x01" + bytes(10) + b"\x01\x00\xb7\x00" + bytes(44)
        self.assertTrue(portable.object_bytes("aarch64-unknown-linux-gnu", elf))
        self.assertFalse(portable.object_bytes("x86_64-unknown-linux-gnu", elf))

    def test_mach_object_kind(self):
        mach = b"\xcf\xfa\xed\xfe\x07\0\0\x01" + bytes(4) + b"\x01" + bytes(19)
        self.assertTrue(portable.object_bytes("x86_64-apple-darwin", mach))
        self.assertFalse(portable.object_bytes("aarch64-apple-darwin", mach))

    def test_mach_executable_is_not_an_object(self):
        mach = b"\xcf\xfa\xed\xfe\x0c\0\0\x01" + bytes(4) + b"\x02" + bytes(19)
        self.assertFalse(portable.object_bytes("aarch64-apple-darwin", mach))

    def test_coff_needs_a_section(self):
        self.assertFalse(portable.object_bytes("x86_64-pc-windows-msvc", b"\x64\x86" + bytes(18)))

    def test_coff_machine_matches(self):
        obj = b"\x64\xaa\x01" + bytes(17)
        self.assertTrue(portable.object_bytes("aarch64-pc-windows-msvc", obj))
        self.assertFalse(portable.object_bytes("x86_64-pc-windows-msvc", obj))

    def test_coff_rejects_an_optional_header(self):
        obj = b"\x64\x86\x01" + bytes(13) + b"\x01" + bytes(3)
        self.assertFalse(portable.object_bytes("x86_64-pc-windows-msvc", obj))

    def test_no_implicit_architecture_fallback(self):
        with self.assertRaisesRegex(ValueError, "unsupported"):
            portable.object_bytes("riscv64-unknown-linux-gnu", bytes(64))


class NativeInputs(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.adapter = self.root / ("fai-clif-adapter" + portable.SUFFIX)
        self.adapter.write_bytes(b"native adapter")
        self.tools = {"fai-clif-adapter": self.adapter}

    def test_a_second_cargo_selection_cannot_replace_the_selected_tools(self):
        self.adapter.chmod(0o755)
        tools = portable.freeze_tools(self.root / "frozen", self.tools)
        # Cargo can relink the same path with another selection of features.
        self.adapter.write_bytes(b"adapter with test features")
        self.assertEqual(tools["fai-clif-adapter"].read_bytes(), b"native adapter")
        if os.name != "nt":
            self.assertTrue(os.access(tools["fai-clif-adapter"], os.X_OK))

    def test_a_change_while_copying_fails_before_a_build(self):
        copy = shutil.copy2

        def replace(path, output):
            copy(path, output)
            path.write_bytes(b"new feature set")

        with patch.object(portable.shutil, "copy2", side_effect=replace):
            with self.assertRaisesRegex(ValueError, "changed during tool selection"):
                portable.freeze_tools(self.root / "frozen", self.tools)

    def test_a_bad_copy_cannot_replace_the_original(self):
        def broken(path, output):
            output.write_bytes(b"partial")

        with patch.object(portable.shutil, "copy2", side_effect=broken):
            with self.assertRaisesRegex(ValueError, "changed during tool selection"):
                portable.freeze_tools(self.root / "frozen", self.tools)

    def generation(self, change):
        files = self.root / "source"
        files.mkdir()
        (files / "Main.fai").write_text("module Main\n")
        first, linker = self.root / "producer", self.root / "cc"
        first.write_bytes(b"compiler")
        linker.write_bytes(b"linker")
        second = self.root / "two"
        program = second / "work/0" / ("program" + portable.SUFFIX)

        def command(args, **kwargs):
            if args[0] == program:
                return SimpleNamespace(stdout=b'{"schemaVersion":1,"compiler":"fai-boot"}')
            self.assertEqual(args[0], first)
            program.parent.mkdir(parents=True)
            program.write_bytes(b"built compiler")
            if change:
                change(first, linker)
            result = dict(program=str(program), locals={}, signatures={}, work={})
            return SimpleNamespace(stdout=json.dumps(result).encode(), stderr=b"")

        # Keep the actual argument construction, file digests and publication.
        # Only native execution and interpretation of the synthetic work are stubbed.
        with (patch.object(portable.shutil, "which", return_value=str(linker)),
              patch.object(portable, "command", side_effect=command),
              patch.object(portable.subprocess, "run"),
              patch.object(portable.rebuild, "snapshot", return_value={}),
              patch.object(portable, "compare_inputs", return_value={})):
            return portable.generation(first, self.tools, self.root / "kit", {"nativeFlags": []},
                                       "x86_64-unknown-linux-gnu", self.root, files, "two")

    def test_recorded_tool_digests_reconstruct_the_original_cache_identity(self):
        _, report = self.generation(None)
        tools, identity = native.tool_identity(self.root / "producer", self.adapter, self.root / "kit")
        self.assertEqual(report["producer"], tools["compiler"])
        self.assertEqual(report["adapter"], tools["adapter"])
        self.assertIn(identity, report["args"])

    def test_changed_adapter_cannot_be_recorded_under_an_earlier_cache_identity(self):
        with self.assertRaisesRegex(ValueError, "producer or adapter changed"):
            self.generation(lambda *_: self.adapter.write_bytes(b"replacement adapter"))
        self.assertFalse((self.root / "two/generation.json").exists())

    def test_the_producer_must_be_stable_through_snapshotting(self):
        with self.assertRaisesRegex(ValueError, "producer or adapter changed"):
            self.generation(lambda producer, _: producer.write_bytes(b"replacement producer"))
        self.assertFalse((self.root / "two/generation.json").exists())

    def test_linker_replacement_invalidates_a_generation(self):
        with self.assertRaisesRegex(ValueError, "linker changed"):
            self.generation(lambda _, linker: linker.write_bytes(b"replacement linker"))
        self.assertFalse((self.root / "two/generation.json").exists())


class Reproduction(unittest.TestCase):
    def setUp(self):
        self.second = {
            "producer": "first", "executable": "self", "sdk": "kit", "target": "host",
            "linker": "cc", "adapter": "emit", "observations": {"work": 10},
            "snapshot": {"typed": "core"}, "objects": {"def": "one"},
        }
        self.third = {**deepcopy(self.second), "producer": "self"}

    def test_producer_and_elapsed_cost_may_differ(self):
        self.third["elapsedNs"] = 50
        portable.identical(self.second, self.third)

    def test_cannot_build_twice_with_the_seed(self):
        with self.assertRaisesRegex(ValueError, "producer"):
            portable.identical(self.second, self.second)

    def test_different_codegen_tool_is_rejected(self):
        self.third["adapter"] = "other"
        with self.assertRaisesRegex(ValueError, "adapter"):
            portable.identical(self.second, self.third)

    def test_typed_disagreement_cannot_hide_behind_equal_objects(self):
        self.third["snapshot"]["typed"] = "changed"
        with self.assertRaisesRegex(ValueError, "snapshot"):
            portable.identical(self.second, self.third)

    def test_reject_an_unreachable_object(self):
        self.third["objects"]["extra"] = "new"
        with self.assertRaisesRegex(ValueError, "objects"):
            portable.identical(self.second, self.third)

    def test_executable_digests_are_exact(self):
        self.third["executable"] = "other"
        with self.assertRaisesRegex(ValueError, "executable"):
            portable.identical(self.second, self.third)

    def test_semantic_comparison_retains_the_owner_of_each_layout(self):
        entry = {"typed": "input", "owned": "body", "blocks": 8, "representations": "first"}
        entries = {"A.f": entry, "A.g": {**entry, "representations": "second"}}
        record = {"snapshot": {"definitions": entries}, "objects": {"$launcher", *entries},
                  "observations": {"locals": "names", "signatures": "types"}}
        original = portable.semantics(record)
        entries["A.f"], entries["A.g"] = entries["A.g"], entries["A.f"]
        self.assertEqual(original["blocks"], 16)
        self.assertNotEqual(portable.semantics(record)["representations"], original["representations"])

    def test_unaccounted_object_cannot_disappear_from_semantic_comparison(self):
        record = {"snapshot": {"definitions": {}}, "objects": {"$launcher", "A.extra"}}
        with self.assertRaisesRegex(ValueError, "incomplete semantic"):
            portable.semantics(record)

    def test_repacking_is_independent_of_file_times_and_input_order(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cli = root / "bin/fai"
            cli.parent.mkdir()
            cli.write_bytes(b"client")
            (root / "candidate.json").write_bytes(b"{}")
            files = rebuild.inventory(root)
            portable.pack(root, files, root / "before.zip")
            os.utime(cli, (0, 0))
            portable.pack(root, dict(reversed(files.items())), root / "after.zip")
            self.assertEqual((root / "before.zip").read_bytes(), (root / "after.zip").read_bytes())
            with zipfile.ZipFile(root / "before.zip") as archive:
                self.assertEqual(archive.getinfo("bin/fai").external_attr >> 16, 0o100755)
                self.assertEqual(archive.getinfo("candidate.json").external_attr >> 16, 0o100644)


class CompilationTests(unittest.TestCase):
    def setUp(self):
        self.row = {"schemaVersion": 1, "ok": True, "diagnostics": [],
                    "objects": [], "signatures": {"Probe.probe": "Int -> Int"}, "program": None}

    def test_error_status_without_diagnostic(self):
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            services.validated({**self.row, "ok": False})

    def test_error_published_a_program(self):
        with self.assertRaisesRegex(ValueError, "published"):
            services.validated({**self.row, "ok": False, "diagnostics": ["error"],
                                        "program": "old"})

    def test_leaking_scalar_program(self):
        report = {"domain": "fai-object-storage-v1", "baselineLiveObjects": 0, "finalLiveObjects": 1}
        with self.assertRaisesRegex(ValueError, "unbalanced"):
            services.allocation_report(b"fai-allocation-stats: " + json.dumps(report).encode())

    def test_missing_allocation_window(self):
        with self.assertRaisesRegex(ValueError, "allocation window"):
            services.allocation_report(b"")


class ServiceEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.compilation = {"schemaVersion": 1, "ok": True, "diagnostics": [], "objects": [],
                            "program": None}
        self.case = {"code": "FAI6001", "status": "failed", "kind": "forall",
                     "span": [12, 20], "message": "Succ Zero"}
        self.result = {"schemaVersion": 1, "ok": False, "compilation": self.compilation,
                       "results": [self.case]}

    def test_compiler_fixture_build_has_its_own_timeout(self):
        with patch("bootstrap_native.subprocess.check_output", side_effect=TimeoutError) as command:
            with self.assertRaises(TimeoutError):
                services.build(lambda *_: ["compiler"], Path("driver"), ["entry.fai"], timeout=900)
        command.assert_called_once_with(["compiler", "--", "entry.fai"], timeout=900)

    def test_ordinary_build_retains_its_timeout(self):
        with patch("bootstrap_native.subprocess.check_output", side_effect=TimeoutError) as command:
            with self.assertRaises(TimeoutError):
                services.build(lambda *_: ["compiler"], Path("example"), ["main.fai"])
        command.assert_called_once_with(["compiler", "--", "main.fai"], timeout=150)

    def test_dropped_worker_failure_rejected(self):
        self.result["ok"] = True
        with self.assertRaisesRegex(ValueError, "inconsistent case summary"):
            services.worker(self.result)

    def test_failed_compilation_cannot_start_cases(self):
        self.compilation.update(ok=False, diagnostics=[{"code": "FAI3001"}])
        with self.assertRaisesRegex(ValueError, "executed tests"):
            services.worker(self.result)

    def test_success_requires_both_output_streams(self):
        with self.assertRaisesRegex(ValueError, "execution status"):
            services.worker({"schemaVersion": 1, "ok": True, "compilation": self.compilation,
                                       "stdout": "ok"})
