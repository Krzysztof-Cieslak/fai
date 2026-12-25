"""The Fai edit loop reuses only the trusted installation's host tools."""

from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_dev as dev
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import bootstrap_verify as verify
import compiler


class DevelopmentLoop(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.project = self.root / "compiler"
        (self.project / "src").mkdir(parents=True)
        self.main = self.project / "src/Main.fai"
        self.main.write_text("module Main\nlet value = 42\n")
        (self.project / "fai.toml").write_text("manifest-version = 1\n")
        (self.project / "fai.lock").write_text("frozen")
        self.seed = self.root / "trusted installation"
        metadata = {"compiler": {"sourceId": "a" * 64, "target": "test", "toolBuildId": "b" * 64}}
        sdk = self.root / "existing SDK"
        sdk.mkdir()
        rebuild.write(sdk / "manifest.json", metadata)
        for item in ("client", "adapter", "producer"):
            (self.root / item).write_bytes(item.encode())
        tools = {"bootstrap_client": self.root / "client", "fai-clif-adapter": self.root / "adapter"}
        self.cli, self.original = portable.stage(self.root / "producer", self.seed, sdk, metadata,
                                                 tools, {"Main.fai": "previous source"})
        self.before = rebuild.inventory(self.seed)
        self.calls = []

    @staticmethod
    def info(command, **_):
        client, action = command
        if action != "build-info":
            raise AssertionError(command)
        file = client.parent.parent / "candidate.json"
        manifest = json.loads(file.read_bytes())
        identity = compiler.file_digest(file)
        return json.dumps({"toolBuildId": identity, "backendBuildId": identity,
                           "target": manifest["target"], "sourceId": manifest["sources"]}).encode()

    def execute(self, args, **options):
        self.calls.append(args)
        if args[0] == self.cli:
            self.assertTrue(options["check"])
            self.assertEqual(args[-5:-1], ["build", "--bin", "fai-boot", "--out"])
            args[-1].write_bytes(b"rebuilt")
            return subprocess.CompletedProcess(args, 0)
        root = args[0].parent.parent
        self.assertNotEqual(root, self.seed)
        executable = root / "libexec" / ("fai-compiler" + portable.SUFFIX)
        self.assertEqual(executable.read_bytes(), b"rebuilt")
        self.assertEqual(rebuild.inventory(root / "sdk"), rebuild.inventory(self.seed / "sdk"))
        selected = json.loads((root / "candidate.json").read_bytes())
        self.assertEqual(selected, {**self.original, "compiler": compiler.file_digest(executable),
                                    "sources": rebuild.digest(["a" * 64, rebuild.inventory(self.project / "src")])})
        return subprocess.CompletedProcess(args, 7)

    def exercise(self, run=None, **options):
        with (patch("bootstrap_dev.subprocess.check_output", side_effect=self.info),
              patch("bootstrap_dev.subprocess.run", side_effect=run or self.execute)):
            return dev.run(self.seed, ["run", "Main.fai", "--", "two words"], root=self.root, **options)

    def test_rebuild_uses_the_kit_and_preserves_arguments_and_exit_code(self):
        self.assertEqual(self.exercise(), 7)
        build, trial = self.calls
        self.assertEqual(build[:5], [self.cli, "--no-local", "--frozen", "-C", self.project])
        self.assertEqual(trial[1:], ["--no-daemon", "run", "Main.fai", "--", "two words"])
        self.assertFalse(trial[0].exists())
        self.assertEqual(rebuild.inventory(self.seed), self.before)

    def test_isolated_producer_does_not_start_a_daemon(self):
        self.assertEqual(self.exercise(daemon=False), 7)
        self.assertIn("--no-daemon", self.calls[0])

    def test_native_suite_uses_the_rebuilt_client(self):
        with (patch("bootstrap_dev.subprocess.check_output", side_effect=self.info),
              patch("bootstrap_dev.subprocess.run", side_effect=self.execute),
              patch("bootstrap_dev.verify.run_perceus") as measure):
            self.assertEqual(dev.run(self.seed, [], perceus=True, root=self.root), 0)
        measure.assert_called_once()
        client, project, work = measure.call_args.args
        self.assertEqual(project, self.project / "perceus")
        self.assertEqual(client.parent.parent, work / "kit")
        self.assertFalse(work.exists())

    def test_build_failure_never_runs_the_old_compiler_as_the_trial(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.exercise(subprocess.CalledProcessError(1, "build"))
        self.assertEqual(list((self.root / "target").iterdir()), [])
        self.assertEqual(rebuild.inventory(self.seed), self.before)

    def test_edit_during_build_is_not_credited_to_the_new_source(self):
        def edit(args, **options):
            self.main.write_text("module Main\nlet value = 0\n")
            return self.execute(args, **options)
        with self.assertRaisesRegex(ValueError, "inputs changed"):
            self.exercise(edit)
        self.assertEqual(len(self.calls), 1)

    def test_changed_native_input_stops_before_the_new_compiler_runs(self):
        def change(args, **options):
            adapter = self.seed / "libexec" / ("fai-clif-adapter" + portable.SUFFIX)
            adapter.write_bytes(b"replacement")
            return self.execute(args, **options)
        with self.assertRaisesRegex(ValueError, "native inputs changed"):
            self.exercise(change)
        self.assertEqual(len(self.calls), 1)

    def test_damaged_client_is_not_executed(self):
        self.cli.write_bytes(b"new bytes")
        with patch("bootstrap_dev.subprocess.check_output") as probe:
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                dev.identify(self.seed)
        probe.assert_not_called()

    def test_wrong_build_identity_is_rejected(self):
        info = json.loads(self.info([self.cli, "build-info"]))
        info["backendBuildId"] = "c" * 64
        with patch("bootstrap_dev.subprocess.check_output", return_value=json.dumps(info).encode()):
            with self.assertRaisesRegex(ValueError, "did not activate"):
                dev.identify(self.seed)

    def test_arguments_after_the_command_separator_are_opaque(self):
        command = ["run", "Main.fai", "--", "--kit", "other", "--perceus"]
        with (patch.object(sys, "argv", ["dev", "--kit", str(self.seed), "--", *command]),
              patch("bootstrap_dev.run", return_value=0) as run):
            self.assertEqual(dev.main(), 0)
        run.assert_called_once_with(self.seed.resolve(), command, perceus=False, daemon=True)

    def test_no_implicit_rebuild_when_the_command_is_missing(self):
        with (patch.object(sys, "argv", ["dev", "--kit", str(self.seed)]),
              redirect_stderr(StringIO()), self.assertRaises(SystemExit) as result):
            dev.main()
        self.assertEqual(result.exception.code, 2)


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
