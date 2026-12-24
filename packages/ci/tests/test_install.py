"""Authenticate release downloads and restored archives before activating a compiler."""

import hashlib
import io
import json
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import install


def digest(data):
    return hashlib.sha256(data).hexdigest()


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.cache, self.destination = root / "downloads", root / "test compiler"
        self.cache.mkdir()
        self.manifest = self.cache / "release.json"
        self.version = "1.2.3-pre.1"
        self.target = "x86_64-unknown-linux-gnu"
        self.binary = b"release executable"
        self.probe = self.enterContext(patch.object(install.subprocess, "check_output"))
        self.fetch = self.enterContext(patch.object(install.urllib.request, "urlopen",
                                                    side_effect=AssertionError("unexpected network access")))

    def release(self, windows=False):
        if windows:
            self.target = "x86_64-pc-windows-msvc"
        filename = f"fai-{self.version}-{self.target}." + ("zip" if windows else "tar.gz")
        self.archive = self.cache / filename
        if windows:
            with zipfile.ZipFile(self.archive, "w") as output:
                output.writestr("bin/fai.exe", self.binary)
        else:
            with tarfile.open(self.archive, "w:gz") as output:
                member = tarfile.TarInfo("bin/fai")
                member.size = len(self.binary)
                member.mode = 0o755
                output.addfile(member, io.BytesIO(self.binary))
        info = {"version": self.version, "target": self.target, "profile": "release",
                "toolBuildId": "b" * 64, "debugAssertions": False}
        self.probe.return_value = json.dumps(info)
        entry = {"buildInfo": info, "compiler": {"name": filename, "size": self.archive.stat().st_size,
                 "executableSha256": digest(self.binary), "sha256": digest(self.archive.read_bytes())}}
        self.document = {"version": self.version, "kind": "fai-compiler", "tag": "v" + self.version,
                         "schemaVersion": 1, "targets": {self.target: entry}}
        self.pin()

    def pin(self):
        self.manifest.write_bytes(json.dumps(self.document).encode())
        self.pinned = {"version": self.version, "releaseSha256": digest(self.manifest.read_bytes())}

    def install(self):
        return install.install(self.destination, self.cache, self.pinned, self.target)

    def test_cold_install_fetches_only_the_versioned_manifest_and_host_archive(self):
        self.release()
        files = [self.manifest, self.archive]
        self.fetch.side_effect = [io.BytesIO(path.read_bytes()) for path in files]
        for path in files:
            path.unlink()
        binary = self.install()
        base = f"https://github.com/Krzysztof-Cieslak/fai/releases/download/v{self.version}/"
        self.assertEqual([call.args[0] for call in self.fetch.call_args_list], [base + path.name for path in files])
        self.assertEqual(binary.read_bytes(), self.binary)
        self.probe.assert_called_once_with([binary, "build-info"], timeout=60)

    def test_cached_tarball_is_verified_offline(self):
        self.release()
        self.assertEqual(self.install(), self.destination / "bin/fai")
        self.fetch.assert_not_called()

    def test_cached_windows_archive_contains_a_native_client(self):
        self.release(windows=True)
        self.assertEqual(self.install(), self.destination / "bin/fai.exe")

    def test_changed_release_manifest_is_rejected_before_extraction(self):
        self.release()
        self.manifest.write_bytes(self.manifest.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.install()
        self.assertFalse(self.destination.exists())

    def test_modified_cache_hit_cannot_run_a_client(self):
        self.release()
        data = self.archive.read_bytes()
        self.archive.write_bytes(bytes([data[0] ^ 1]) + data[1:])
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.install()
        self.probe.assert_not_called()
        self.assertFalse(self.destination.exists())

    def test_truncated_download_is_not_cached(self):
        self.release()
        self.archive.unlink()
        self.fetch.side_effect = [io.BytesIO(b"short")]
        with self.assertRaisesRegex(ValueError, "size"):
            self.install()
        self.assertFalse(self.archive.exists())
        self.probe.assert_not_called()

    def test_unavailable_release_does_not_trigger_a_source_build(self):
        self.release()
        self.archive.unlink()
        self.fetch.side_effect = OSError("unavailable")
        with self.assertRaisesRegex(OSError, "unavailable"):
            self.install()
        self.probe.assert_not_called()

    def test_floating_release_is_rejected(self):
        self.release()
        self.pinned["version"] = "latest"
        with self.assertRaisesRegex(ValueError, "exact published"):
            self.install()

    def test_different_release_with_the_same_manifest_digest_is_rejected(self):
        self.release()
        self.pinned["version"] = "1.2.2"
        with self.assertRaisesRegex(ValueError, "compiler pin"):
            self.install()

    def test_debug_or_development_build_is_rejected(self):
        self.release()
        self.document["targets"][self.target]["buildInfo"]["profile"] = "ci"
        self.pin()
        with self.assertRaisesRegex(ValueError, "release compiler"):
            self.install()
        self.probe.assert_not_called()

    def test_wrong_host_is_rejected_before_extraction(self):
        self.release()
        self.document["targets"][self.target]["buildInfo"]["target"] = "aarch64-apple-darwin"
        self.pin()
        with self.assertRaisesRegex(ValueError, "this host"):
            self.install()
        self.probe.assert_not_called()

    def test_executable_checksum_is_verified_before_running_it(self):
        self.release()
        self.document["targets"][self.target]["compiler"]["executableSha256"] = "0" * 64
        self.pin()
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.install()
        self.probe.assert_not_called()

    def test_different_build_of_the_same_version_is_rejected(self):
        self.release()
        self.probe.return_value = json.dumps({**json.loads(self.probe.return_value), "toolBuildId": "a" * 64})
        with self.assertRaisesRegex(ValueError, "pinned release"):
            self.install()

    def test_existing_destination_remains_untouched(self):
        self.release()
        self.destination.mkdir()
        with self.assertRaises(FileExistsError):
            self.install()
        self.probe.assert_not_called()
