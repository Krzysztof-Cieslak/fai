"""Release archive smoke tests retain the compiler's original build identity."""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch
import warnings
import zipfile

import smoke_compiler
import tooling_packaging


class CompilerCleanupTests(unittest.TestCase):
    @staticmethod
    def locked(code):
        error = PermissionError("executable in use")
        error.winerror = code
        return error

    def test_windows_access_denied_during_shutdown_is_retried(self):
        executable = Mock()
        executable.unlink.side_effect = [self.locked(5), None]
        with patch.object(smoke_compiler.time, "sleep") as wait:
            smoke_compiler.remove_relocated_compiler(executable)
        wait.assert_called_once_with(0.05)
        self.assertEqual(executable.unlink.call_count, 2)

    def test_windows_sharing_violation_is_retried(self):
        executable = Mock()
        executable.unlink.side_effect = [self.locked(32), None]
        with patch.object(smoke_compiler.time, "sleep") as wait:
            smoke_compiler.remove_relocated_compiler(executable)
        wait.assert_called_once_with(0.05)
        self.assertEqual(executable.unlink.call_count, 2)

    def test_permanent_denial_raises_at_the_original_deadline(self):
        executable = Mock()
        failure = self.locked(5)
        executable.unlink.side_effect = [self.locked(32), failure]
        with patch.object(smoke_compiler.time, "monotonic", side_effect=[2, 31.99, 32]), \
                patch.object(smoke_compiler.time, "sleep") as wait:
            with self.assertRaises(PermissionError) as raised:
                smoke_compiler.remove_relocated_compiler(executable)
        self.assertIs(raised.exception, failure)
        wait.assert_called_once_with(0.05)

    def test_unrelated_permission_failures_propagate_immediately(self):
        executable = Mock()
        failure = PermissionError("permission denied")
        executable.unlink.side_effect = failure
        with patch.object(smoke_compiler.time, "sleep") as wait:
            with self.assertRaises(PermissionError) as raised:
                smoke_compiler.remove_relocated_compiler(executable)
        self.assertIs(raised.exception, failure)
        wait.assert_not_called()


class ToolingPackagingTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.binary = self.root / ("fai.exe" if os.name == "nt" else "fai")
        self.binary.write_bytes(b"existing compiler bytes")
        (self.root / "LICENSE").write_bytes(b"license")
        self.info = {"profile": "ci", "debugAssertions": True, "sourceId": "retained"}

    def test_archives_round_trip_before_the_existing_compiler_is_exercised(self):
        observed = []
        make_archive = tooling_packaging.release.make_archive
        def archive(path, files):
            observed.append(json.loads(files["metadata.json"]))
            make_archive(path, files)
        def smoke(arguments, **kwargs):
            self.assertEqual(Path(arguments[-1]).read_bytes(), self.binary.read_bytes())
            self.assertIn("smoke_compiler.py", arguments[1])
        with patch.object(tooling_packaging.subprocess, "check_output", return_value=json.dumps(self.info)), \
                patch.object(tooling_packaging.release, "make_archive", side_effect=archive), \
                patch.object(tooling_packaging.subprocess, "run", side_effect=smoke) as run:
            tooling_packaging.run(self.binary, self.root)
        run.assert_called_once()
        self.assertEqual(observed, [{"kind": "ci-tooling-smoke", "buildInfo": self.info}] * 2)

    def test_changed_archive_payload_fails_before_native_execution(self):
        make_archive = tooling_packaging.release.make_archive
        def corrupt(path, files):
            make_archive(path, {name: value for name, value in files.items() if name != "LICENSE"})
        with patch.object(tooling_packaging.subprocess, "check_output", return_value=json.dumps(self.info)), \
                patch.object(tooling_packaging.release, "make_archive", side_effect=corrupt), \
                patch.object(tooling_packaging.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "changed compiler payloads"):
                tooling_packaging.run(self.binary, self.root)
        run.assert_not_called()

    def test_duplicate_archive_members_are_rejected(self):
        path = self.root / "bad.zip"
        with zipfile.ZipFile(path, "w") as archive, warnings.catch_warnings():
            warnings.simplefilter("ignore", UserWarning)
            archive.writestr("same", b"one")
            archive.writestr("same", b"two")
        with self.assertRaisesRegex(ValueError, "distinct regular files"):
            tooling_packaging.contents(path)

    def test_archive_symlinks_are_rejected(self):
        path = self.root / "bad.zip"
        with zipfile.ZipFile(path, "w") as archive:
            info = zipfile.ZipInfo("link")
            info.create_system = 3
            info.external_attr = 0o120777 << 16
            archive.writestr(info, b"target")
        with self.assertRaisesRegex(ValueError, "distinct regular files"):
            tooling_packaging.contents(path)
