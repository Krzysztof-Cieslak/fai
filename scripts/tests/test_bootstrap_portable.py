"""Portable compiler inventory, native comparisons and client protocol checks."""

from copy import deepcopy
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import queue
import shutil
import sys
import tempfile
import tomllib
from types import SimpleNamespace
import unittest
import zipfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_compatibility as compatibility
import bootstrap_editor as editor
import bootstrap_native as native
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import bootstrap_workspace as workspace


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


class NativeObjects(unittest.TestCase):
    def test_both_manual_checks_start_from_a_verified_release_on_the_requested_revision(self):
        workflows = portable.ROOT / ".github/workflows"
        isolated = (workflows / "bootstrap.yml").read_text()
        native = (workflows / "bootstrap-native.yml").read_text()
        self.assertIn("uses: ./.github/actions/producer", isolated)
        self.assertIn("uses: ./.github/actions/producer", native)
        producer = (portable.ROOT / ".github/actions/producer/action.yml").read_text()
        self.assertIn("scripts/compiler.py fetch-producer", producer)
        self.assertIn("scripts/qualify_compiler.py isolated", isolated)
        self.assertIn("scripts/qualify_compiler.py native", native)
        self.assertNotIn("scripts/bootstrap.py self-build", isolated)
        self.assertNotIn("scripts/bootstrap_portable.py --target", native)
        self.assertIn("ref: ${{ github.sha }}", isolated)
        self.assertIn("BOOTSTRAP_REVISION: ${{ github.sha }}", native)

    def test_evidence_upload_cannot_include_a_restored_run(self):
        workflow = (portable.ROOT / ".github/workflows/bootstrap-native.yml").read_text()
        native = workflow.split("  native:\n", 1)[1].split("  comparison:\n", 1)[0]
        prepared, outputs = native.split("python -Bu scripts/qualify_compiler.py native --target", 1)
        self.assertLess(prepared.index("Swatinem/rust-cache"), prepared.index("shutil.rmtree(output)"))
        self.assertIn('output = Path("target/bootstrap")', prepared)
        self.assertLess(outputs.rindex("actions/upload-artifact"), outputs.index('shutil.rmtree("target/bootstrap")'))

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

    def test_native_ci_uses_the_declared_runners_except_intel_macos(self):
        with redirect_stdout(io.StringIO()) as out:
            portable.matrix()
        rows = dict(line.split("=", 1) for line in out.getvalue().splitlines())
        included = json.loads(rows["matrix"])["include"]
        self.assertEqual(tuple(item["target"] for item in included), CI_TARGETS)
        catalog = portable.release.config()["targets"]
        self.assertEqual(included, [item for item in catalog if item["target"] != "x86_64-apple-darwin"])
        self.assertNotIn("macos-15-intel", rows["matrix"])
        self.assertEqual(rows["rust"], portable.bootstrap.pin(native=True)["rust"])

    def test_intel_macos_remains_available_for_explicit_native_builds(self):
        self.assertIn("x86_64-apple-darwin", portable.release_targets())
        self.assertNotIn("x86_64-apple-darwin", portable.targets())

    def test_missing_apple_silicon_runner_cannot_shrink_the_matrix(self):
        hosts = dict(portable.release_targets())
        del hosts["aarch64-apple-darwin"]
        with patch.object(portable, "release_targets", return_value=hosts):
            with self.assertRaisesRegex(ValueError, "native CI"):
                portable.matrix()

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

    def test_package_producers_cannot_agree_on_a_different_program(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rebuild.write(root / "package-products.json", {"rust": "a" * 64, "fai": "b" * 64})
            data = {"signatures": {"A.x": "Int"}, "locals": {"A.x": []}}
            rebuild.write(root / "compiler-package-self-check.json", {"reference": data, "candidate": data})
            observed = {"compiler-package-self-check": rebuild.digest(data)}
            build = {"observations": {"signatures": rebuild.digest(data["signatures"]),
                                      "locals": rebuild.digest({"A.x": [["x", "Int"]]})}}
            with self.assertRaisesRegex(ValueError, "package and direct compiler locals"):
                portable.package_results(root, observed, build)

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


class CatalogFixture(unittest.TestCase):
    """Exercise catalog comparisons with a private example and two public libraries."""

    @classmethod
    def setUpClass(cls):
        root = Path(cls.enterClassContext(tempfile.TemporaryDirectory()))
        cls.enterClassContext(patch.object(compatibility, "PACKAGE_ROOT", root))
        for query in (compatibility.projects, compatibility.catalog):
            query.cache_clear()
            cls.addClassCleanup(query.cache_clear)
        (root / "fai.toml").write_text('[workspace]\nmembers = ["db", "db/examples", "client"]\n')
        for name in ("db", "client"):
            library = root / name
            (library / "src").mkdir(parents=True)
            (library / "fai.toml").write_text(f'[package]\nname = "{name}"\n')
            (library / "src/Library.fai").write_text("module Library\n")
        (root / "db/examples").mkdir()
        (root / "db/examples/fai.toml").write_text('[package]\nname = "db-examples"\npublish = false\n')


class CombinedReports(CatalogFixture):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.folder = Path(temporary.name)
        self.commit = "b" * 40
        self.digest = "a" * 64
        self.files = {"Main.fai": self.digest}
        self.enterContext(patch.object(rebuild, "inventory", return_value=self.files))
        self.enterContext(patch.object(compatibility, "catalog_inputs", return_value=self.files))
        self.enterContext(patch.object(portable.compiler, "source_id", return_value=self.digest))
        source_id = rebuild.digest([self.digest, self.files])
        pin = tomllib.loads((portable.ROOT / "bootstrap/seed.toml").read_text())
        for host in CI_TARGETS:
            settings = {"schemaVersion": 1, "target": host, "profile": "ci", "debugAssertions": True}
            manifest = {"schemaVersion": 1, "compiler": self.digest, "hostToolBuildId": self.digest,
                        "client": self.digest, "adapter": self.digest, "sdk": self.digest,
                        "sources": source_id, "target": host}
            identity = hashlib.sha256(rebuild.canonical(manifest) + b"\n").hexdigest()
            report = {
                "schemaVersion": 1, "target": host, "commit": self.commit, "inputs": self.files,
                "catalog": rebuild.digest(self.files),
                "seed": {"pin": {**pin, "target": host}, "sha256": self.digest,
                         "buildInfo": {**settings, "sourceId": pin["source-id"]}},
                "semantics": {"definitions": 4, "blocks": 20, **dict.fromkeys(portable.SEMANTIC_DIGESTS, self.digest)},
                "manifest": manifest, "objects": 5, "first": self.digest, "second": self.digest,
                "packageProducts": {"rust": self.digest, "fai": self.digest},
                "third": self.digest, "snapshot": self.digest, "archive": self.digest,
                "linker": self.digest, "reports": {"two": self.digest, "three": self.digest},
                "host": {**settings, "sourceId": self.digest, "toolBuildId": self.digest},
                "client": {**settings, "sourceId": source_id, "toolBuildId": identity, "backendBuildId": identity},
                "compatibility": dict.fromkeys(compatibility.required(), self.digest),
                "numericCallbacks": compatibility.numeric_expected(),
                "workspace": {
                    "check": {"cold": 10, "warm": 0},
                    "initial": {"transferred": len(portable.workspace.standard_keys()) + 2,
                                "index": self.digest},
                    "retained": {"recomputed": 0, "transferred": 0, "index": self.digest},
                    "moved": {"transferred": 1}, "type": {"transferred": 2},
                    "objects": 5, "warm": 5, "disk": 5, "changed": ["Provider.add"],
                    "executable": self.digest,
                },
            }
            self.path = self.folder / f"native-{host}.json"
            rebuild.write(self.path, report)

    def verify(self):
        with redirect_stdout(io.StringIO()) as output:
            portable.verify_reports(self.folder, self.commit)
        return output.getvalue()

    def test_valid_native_summary(self):
        report = self.verify()
        self.assertEqual(sum(line.startswith("| `") for line in report.splitlines()), 5)
        self.assertIn("aarch64-apple-darwin", report)
        self.assertNotIn("x86_64-apple-darwin", report)
        self.assertIn("20 ownership blocks", report)

    def test_four_reports_cannot_qualify(self):
        self.path.unlink()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.verify()

    def test_a_wrong_integer_result_is_not_covered_by_matching_client_responses(self):
        data = json.loads(self.path.read_bytes())
        data["numericCallbacks"]["results"]["2"]["aot"] = "ok:wrong:ok:wrong\n"
        rebuild.write(self.path, data)
        with self.assertRaisesRegex(ValueError, "higher-order integer"):
            self.verify()

    def test_missing_unary_callback_run(self):
        data = json.loads(self.path.read_bytes())
        del data["numericCallbacks"]["results"]["1"]
        rebuild.write(self.path, data)
        with self.assertRaisesRegex(ValueError, "higher-order integer"):
            self.verify()

    def test_missing_message_transfer_evidence(self):
        data = json.loads(self.path.read_bytes())
        del data["compatibility"]["transfer-execution"]
        rebuild.write(self.path, data)
        with self.assertRaisesRegex(ValueError, "incomplete client"):
            self.verify()

    def test_intel_mac_cannot_replace_the_apple_silicon_report(self):
        (self.folder / "native-aarch64-apple-darwin.json").rename(
            self.folder / "native-x86_64-apple-darwin.json")
        with self.assertRaisesRegex(ValueError, "missing .*native-aarch64-apple-darwin.json"):
            self.verify()

    def test_unexpected_intel_report_is_not_part_of_this_run(self):
        shutil.copyfile(self.path, self.folder / "native-x86_64-apple-darwin.json")
        with self.assertRaisesRegex(ValueError, "unexpected .*native-x86_64-apple-darwin.json"):
            self.verify()

    def test_reports_must_use_the_same_checkout(self):
        self.commit = "c" * 40
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            self.verify()

    def test_missing_editor_evidence_invalidates_a_run(self):
        row = json.loads(self.path.read_bytes())
        del row["compatibility"]["editor-utf-16"]
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "incomplete client"):
            self.verify()

    def test_a_single_type_query_cannot_replace_the_compiler_symbol_comparison(self):
        row = json.loads(self.path.read_bytes())
        del row["compatibility"]["compiler-symbols"]
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "incomplete client"):
            self.verify()

    def test_a_detailed_standard_document_cannot_replace_the_compact_capability_check(self):
        row = json.loads(self.path.read_bytes())
        del row["compatibility"]["caps-through-standard"]
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "incomplete client"):
            self.verify()

    def test_reject_different_source_library_inventory(self):
        row = json.loads(self.path.read_bytes())
        row["catalog"] = "c" * 64
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            self.verify()

    def test_reject_different_local_inference_despite_host_self_reproduction(self):
        row = json.loads(self.path.read_bytes())
        row["semantics"]["locals"] = "c" * 64
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "different compiler semantics: locals"):
            self.verify()

    def test_reject_incomplete_ownership_coverage(self):
        row = json.loads(self.path.read_bytes())
        row["semantics"]["blocks"] = 3
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "incomplete semantic inventory"):
            self.verify()

    def test_require_assertions_on_every_tool(self):
        row = json.loads(self.path.read_bytes())
        row["host"]["debugAssertions"] = False
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "unverified build settings"):
            self.verify()

    def test_backend_cache_is_specific_to_the_installed_compiler(self):
        row = json.loads(self.path.read_bytes())
        row["client"]["backendBuildId"] = row["host"]["toolBuildId"]
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "identity differs"):
            self.verify()

    def test_reject_a_report_for_an_unrelated_installation(self):
        row = json.loads(self.path.read_bytes())
        row["client"]["toolBuildId"] = "0" * 64
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "identity differs"):
            self.verify()

    def test_reject_extra_native_invalidation(self):
        row = json.loads(self.path.read_bytes())
        row["workspace"]["changed"].append("Main.main")
        rebuild.write(self.path, row)
        with self.assertRaisesRegex(ValueError, "incremental"):
            self.verify()


class Clients(CatalogFixture):
    def test_same_missing_provisional_symbol_on_both_sides_is_an_error(self):
        def pair(label, project, *args):
            return {"symbols": [{"name": "positive", "signature": "Int -> Int"}], "truncated": False}

        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "provisional symbol"):
            compatibility.preview_edits(SimpleNamespace(pair=pair), Path(tmp))

    def test_paired_recovery_retains_the_original_positions(self):
        def pair(label, project, *args):
            self.assertIn(label, compatibility.required())
            shape = next(types for name, _, types in compatibility.PREVIEWS if "preview-" + name == label)
            values = {"positive": "Int -> Int", **shape}
            return {"symbols": [{"name": k, "signature": v} for k, v in values.items()],
                    "truncated": False, "testPosition": int(label == "preview-revert")}

        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "restored editor ranges"):
            compatibility.preview_edits(SimpleNamespace(pair=pair), Path(tmp))

    def test_a_matching_pure_callback_cannot_replace_the_forwarded_row(self):
        def pair(label, *args, **options):
            if label == "transfer-check":
                return {"ok": True, "diagnostics": []}
            return {"target": {"path": "RuntimeTransfer.forward"}, "type": {"display": "('a -> 'b) -> 'a -> 'b"}}

        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "forwarded callback"):
            compatibility.runtime_transfers(SimpleNamespace(pair=pair), Path(tmp))

    def test_failed_build_cannot_reuse_the_previous_transfer_executable(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / ("transfer" + compatibility.SUFFIX)
            path.write_bytes(b"old")
            clients = SimpleNamespace(invoke=lambda *args, **opts: {"ok": True, "artifact": str(path)})
            with self.assertRaisesRegex(ValueError, "missing transfer executable"):
                compatibility.transfer_program("tool", clients, path.parent, "Test.fai", [], "ok")

    def sample_report(self):
        events = [{"kind": "example", "status": "passed"} for _ in range(159)]
        events.extend({"kind": "forall", "status": "passed"} for _ in range(22))
        events.extend({"kind": "test", "status": "passed"} for _ in range(3))
        events.append({"kind": "test", "status": "skipped", "reason": "demonstrates an intentional skip"})
        summary = {"total": 185, "passed": 184, "examples": 159, "properties": 22, "named": 4,
                   "skipped": 1, "filteredOut": 0}
        return {"ok": True, "events": events, "summary": summary}

    def test_preserve_the_documented_sample_skip(self):
        compatibility.check_sample_tests(self.sample_report())

    def test_reject_a_filtered_sample_run(self):
        report = self.sample_report()
        report["summary"]["filteredOut"] = 1
        with self.assertRaisesRegex(ValueError, "incomplete language sample"):
            compatibility.check_sample_tests(report)

    def test_reject_a_missing_sample_property_even_if_the_clients_agree(self):
        report = self.sample_report()
        del report["events"][159]
        report["summary"].update(total=184, passed=183, properties=21)
        with self.assertRaisesRegex(ValueError, "incomplete language sample"):
            compatibility.check_sample_tests(report)

    def test_a_skipped_sample_must_be_the_intentional_skip(self):
        report = self.sample_report()
        report["events"][-1]["reason"] = "unavailable"
        with self.assertRaisesRegex(ValueError, "incomplete language sample"):
            compatibility.check_sample_tests(report)

    def test_deadline_comparisons_use_fresh_processes(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            clients = compatibility.Clients(None, None, {}, folder)
            with self.assertRaisesRegex(ValueError, "independent client process"):
                clients.invoke(None, folder, ["test"], env={"FAI_TEST_TIMEOUT_MS": "42"})
            self.assertEqual(clients.daemons, set())

    def test_compiler_project_keeps_all_source_roles_and_nested_directories(self):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp) / "compiler"
            compatibility.copy_compiler(project)
            root = portable.ROOT / "compiler"
            expected = {p.relative_to(root) for group in ("src", "bench", "tests")
                        for p in (root / group).rglob("*.fai")}
            self.assertEqual({p.relative_to(project) for p in project.rglob("*.fai")}, expected)
            self.assertIn(Path("tests/ProgramEntryTests.fai"), expected)
            self.assertIn("compiler-tests", compatibility.required())

    def test_every_published_source_library_is_a_required_comparison(self):
        members, libraries = compatibility.catalog()
        self.assertIn("db/examples", members)
        self.assertNotIn("db-examples", libraries)
        self.assertIn("catalog-db", compatibility.required())
        self.assertIn("catalog-client", compatibility.required())

    def test_private_examples_and_test_scopes_have_separate_coverage(self):
        projects = compatibility.projects()
        members, libraries = compatibility.catalog()
        self.assertEqual(len(projects), len(members))
        self.assertEqual(projects["db-examples"][0], "db/examples")
        self.assertNotIn("db-examples", libraries)
        self.assertIn("catalog-member-db-examples", compatibility.required())
        self.assertIn("catalog-member-db", compatibility.required())
        self.assertIn("catalog-db", compatibility.required())

    def test_package_queries_select_the_helpers_in_their_own_scope(self):
        calls = []

        def pair(label, project, *args, **options):
            self.assertIn(label, compatibility.required())
            self.assertEqual(options, {"direct": True, "frozen": True})
            calls.append(args)
            text = "Reader 'a 'e -> Result / 'e" if args[-1] == "compression" else "'a -> Check"
            return {"target": {"path": args[2]}, "type": {"display": text}}

        compatibility.catalog_effects(SimpleNamespace(pair=pair), Path("packages"))
        self.assertEqual(calls, [
            ("query", "type", "CompressionStreamSpec.collect", "--package", "compression"),
            ("query", "type", "GzipSpec.producer", "--package", "web"),
        ])

    def test_even_matching_clients_cannot_silently_close_the_reader(self):
        def pair(*args, **kwargs):
            return {"target": {"path": "CompressionStreamSpec.collect"}, "type": {"display": "Reader 'a {} -> Result"}}

        with self.assertRaisesRegex(ValueError, "reader's effect"):
            compatibility.catalog_effects(SimpleNamespace(pair=pair), Path("packages"))

    def test_effectful_writer_cannot_be_charged_at_construction(self):
        def pair(label, project, *args, **options):
            text = "Reader 'a 'e -> Result / 'e" if args[-1] == "compression" else "'a -> Check / { Net }"
            return {"target": {"path": args[2]}, "type": {"display": text}}

        with self.assertRaisesRegex(ValueError, "deferred writer"):
            compatibility.catalog_effects(SimpleNamespace(pair=pair), Path("packages"))

    def callback_history(self, replacement=None):
        observed = {}

        def pair(label, project, *args, **options):
            observed[label] = (project / "Bad.fai").read_text()
            self.assertIn(label, compatibility.required())
            if label == "callback-diagnostic":
                self.assertEqual((args, options), (("check", "--no-examples"), {"status": 1}))
                return {"diagnostics": [{"code": "FAI3001", "primary": {"file": "Bad.fai"}}]}
            self.assertEqual(args, ("query", "type", "Bad.use"))
            effect = "{ Clock | 'e }" if label == "callback-repaired" else "'e"
            display = f"(() -> () / {effect}) -> () / {effect}"
            return {"type": {"display": "{unknown}" if replacement == label else display}}

        with tempfile.TemporaryDirectory() as directory:
            compatibility.callback_edits(SimpleNamespace(pair=pair), Path(directory))
        return observed

    def test_callback_reversion_compares_the_original_source(self):
        seen = self.callback_history()
        self.assertEqual(seen["callback-diagnostic"], seen["callback-provisional"])
        self.assertEqual(seen["callback-provisional"], seen["callback-reverted"])
        self.assertNotEqual(seen["callback-repaired"], seen["callback-reverted"])

    def test_a_missing_provisional_type_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "lost the forwarded effect"):
            self.callback_history("callback-provisional")

    def test_a_repaired_callback_must_show_the_new_constraint(self):
        with self.assertRaisesRegex(ValueError, "repaired application"):
            self.callback_history("callback-repaired")

    def test_a_reverted_callback_cannot_lose_its_original_type(self):
        with self.assertRaisesRegex(ValueError, "reverted callback type"):
            self.callback_history("callback-reverted")

    def caller_history(self, fault=None):
        sources = {}

        def pair(label, project, *args, **options):
            self.assertIn(label, compatibility.required())
            self.assertNotIn(label, sources)
            source = (project / "Bad.fai").read_bytes()
            sources[label] = source
            if args[0] == "check":
                self.assertEqual((args, options), (("check", "--no-examples"), {"status": 1}))
                errors = []
                for term in (b"false", b"through 0"):
                    if term not in source:
                        continue
                    start = source.index(term)
                    errors.append({"code": "FAI3001", "primary": {
                        "file": "Bad.fai", "byteStart": start, "byteEnd": start + len(term)}})
                if label == "caller-diagnostic" and fault == "cascade":
                    errors.append(errors[0])
                if label == "caller-conflict" and fault == "missing":
                    errors.pop()
                if fault == "offset":
                    errors[0]["primary"]["byteStart"] -= 1
                return {"diagnostics": errors}
            self.assertEqual((args, options), (("query", "type", "Bad.through"), {}))
            result = "String" if b'"yes"' in source else "Int"
            return {"target": {"path": args[-1]},
                    "type": {"display": "{unknown}" if label == fault else f"Bool -> {result}"}}

        with tempfile.TemporaryDirectory() as directory:
            compatibility.caller_edits(SimpleNamespace(pair=pair), Path(directory))
        return sources

    def test_caller_reversion_uses_the_same_dependent_sources(self):
        history = self.caller_history()
        original = history["caller-diagnostic"]
        self.assertIn(b"let through b = apply b", original)
        self.assertEqual(history["caller-provisional"], original)
        self.assertEqual(history["caller-reverted"], original)
        self.assertIn(b"let wrong = through 0", history["caller-conflict"])
        self.assertIn(b"public unfinished", history["caller-incomplete"])
        self.assertNotEqual(history["caller-repaired"], original)

    def test_matching_clients_cannot_repeat_a_callee_error_at_valid_uses(self):
        with self.assertRaisesRegex(ValueError, "caller-diagnostic: incorrect errors"):
            self.caller_history("cascade")

    def test_a_failed_callee_must_still_constrain_a_later_argument(self):
        with self.assertRaisesRegex(ValueError, "caller-conflict: incorrect errors"):
            self.caller_history("missing")

    def test_callee_diagnostics_count_utf8_bytes(self):
        with self.assertRaisesRegex(ValueError, "caller-diagnostic: incorrect errors"):
            self.caller_history("offset")

    def test_an_incomplete_sibling_must_keep_the_callers_type(self):
        with self.assertRaisesRegex(ValueError, "caller-incomplete: wrong inferred type"):
            self.caller_history("caller-incomplete")

    def test_repair_preserves_the_callers_new_result_type(self):
        with self.assertRaisesRegex(ValueError, "caller-repaired: wrong inferred type"):
            self.caller_history("caller-repaired")

    def test_catalog_rejects_another_platforms_graph(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "fai.lock"
            lock.write_text('[[graphs]]\nroot="pkg"\ntarget="other"\n')
            with self.assertRaisesRegex(ValueError, "incomplete native package"):
                compatibility.check_graphs(lock, "host", {"pkg"})

    def test_catalog_rejects_duplicate_root_graphs(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "fai.lock"
            lock.write_text('[[graphs]]\nroot="pkg"\ntarget="host"\n' * 2)
            with self.assertRaisesRegex(ValueError, "incomplete native package"):
                compatibility.check_graphs(lock, "host", {"pkg"})

    def test_review_every_comparison_before_rejecting_a_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            clients = compatibility.Clients(None, None, {}, root)
            with patch.object(compatibility.sys, "stderr", io.StringIO()), redirect_stdout(io.StringIO()):
                clients.record("different", [{"type": "Bool"}, {"type": "Int"}])
                clients.record("later", [True, True])
            self.assertIn("different", json.loads((root / "failures.json").read_bytes()))
            self.assertIn("later", clients.observations)
            self.assertNotIn("different", clients.observations)
            with self.assertRaisesRegex(ValueError, "failed native comparisons: different"):
                clients.verified()

    def test_record_a_failed_process_and_still_stop_both_daemons(self):
        def failed(clients, project):
            raise ValueError("unexpected exit")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            clients = compatibility.Clients(None, None, {}, root)
            with patch.object(compatibility.sys, "stderr", io.StringIO()), patch.object(clients, "stop") as stop:
                clients.run("project", failed, root)
            stop.assert_called_once()
            self.assertEqual(clients.failures, {"project": "unexpected exit"})
            with self.assertRaisesRegex(ValueError, "failed native comparisons"):
                clients.verified()

    def test_preserve_counterexample_across_time_normalization(self):
        report = {"schemaVersion": 2, "summary": {"elapsedMs": 3}, "events": [{"counterexample": "x = 3"}]}
        self.assertEqual(compatibility.normalize(report, "test"),
                         {"schemaVersion": 2, "summary": {}, "events": [{"counterexample": "x = 3"}]})

    def test_no_negative_duration(self):
        with self.assertRaisesRegex(ValueError, "duration"):
            compatibility.normalize({"schemaVersion": 2, "summary": {"elapsedMs": -1}, "events": []}, "test")

    def test_test_command_requires_the_versioned_test_report(self):
        with self.assertRaisesRegex(ValueError, "schema"):
            compatibility.normalize({"schemaVersion": 1, "diagnostics": []}, "test")

    def test_query_still_uses_the_general_schema(self):
        row = {"schemaVersion": 1, "definitions": []}
        self.assertEqual(compatibility.normalize(row, "query"), row)

    def test_keep_the_diagnostic_location(self):
        with self.assertRaisesRegex(ValueError, "check differs"):
            compatibility.equal("check", {"byteStart": 12}, {"byteStart": 11})

    def test_encoding_matters_after_an_astral_scalar(self):
        text = "module A\n🙂λx"
        self.assertEqual(editor.position(text, "x", 0, "utf-16"), {"line": 1, "character": 3})
        self.assertEqual(editor.position(text, "x", 0, "utf-8"), {"line": 1, "character": 6})

    def test_truncated_editor_message(self):
        with self.assertRaisesRegex(ValueError, "truncated"):
            editor.read(io.BytesIO(b"Content-Length: 20\r\n\r\n{}"))

    def test_duplicate_editor_size(self):
        with self.assertRaisesRegex(ValueError, "duplicate"):
            editor.read(io.BytesIO(b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}"))

    def test_one_message_consumes_exactly_one_payload(self):
        data = b'{"jsonrpc":"2.0","id":1,"result":null}'
        reader = io.BytesIO(f"Content-Length: {len(data)}\r\n\r\n".encode() + data + b"next")
        self.assertEqual(editor.read(reader)["id"], 1)
        self.assertEqual(reader.read(), b"next")
