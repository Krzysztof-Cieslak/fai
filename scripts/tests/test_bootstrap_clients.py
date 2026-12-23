"""Installed-client qualification rejects stale binaries, skips and silent fallbacks."""

import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cli_cases as clients


class ClientReplay(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.compiler = self.root / "target/ci/fai"
        self.binary = self.compiler.parent / "deps/publish-abcdef"
        self.binary.parent.mkdir(parents=True)
        self.binary.write_bytes(b"test")
        self.version = "0.2.0"
        self.path = f"# env-dep:CARGO_BIN_EXE_fai={self.compiler}\n"
        self.info = self.binary.with_suffix(".d")
        self.info.write_text(self.path)
        self.log = b"test output ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n"

    def test_cargo_identity_and_version(self):
        self.info.write_text(self.path + "# env-dep:CARGO_PKG_VERSION=0.2.0\n")
        self.assertEqual(clients.invocation(self.binary, self.version), self.compiler)

    def test_stale_publish_binary(self):
        self.info.write_text(self.path + "# env-dep:CARGO_PKG_VERSION=0.1.0\n")
        with self.assertRaisesRegex(ValueError, "versions differ"):
            clients.invocation(self.binary, self.version)

    def test_another_workspace_executable(self):
        self.info.write_text("# env-dep:CARGO_BIN_EXE_fai=/elsewhere/fai\n")
        with self.assertRaisesRegex(ValueError, "CLI path"):
            clients.invocation(self.binary, self.version)

    def test_native_test_must_invoke_the_relocated_driver(self):
        self.assertFalse(clients.passed("fai-tests::native", "output", 0, self.log))
        self.assertTrue(clients.passed("fai-tests::native", "output", 0, self.log + clients.MARKER))

    def test_editor_requires_a_completed_stdio_session(self):
        self.assertFalse(clients.passed("fai-lsp::server", "output", 0, self.log))
        self.assertTrue(clients.passed("fai-lsp::server", "output", 0, self.log + clients.MARKER))

    def test_editor_uses_the_installed_endpoint(self):
        command = clients.command(self.root, self.root / "kit", "fai-lsp::server", self.binary, self.version)
        self.assertEqual(command[command.index("FAI_BOOTSTRAP_TEST_CLIENT") + 1], clients.CLIENT)
        self.assertIn(self.root / "crates/fai-lsp", command)

    def test_ignored_foreign_tool_failure(self):
        self.assertFalse(clients.passed("fai-tests::native", "output", 0,
                                        self.log + clients.MARKER + b"\nskipping: no compiler"))

    def test_unrequested_test_does_not_count(self):
        self.assertFalse(clients.passed("fai-cli::run", "other", 0, self.log))

    def test_a_runner_timeout_cannot_pass(self):
        self.assertFalse(clients.passed("fai-cli::run", "output", None, self.log))

    def test_select_the_cargo_artifact_even_with_a_newer_sibling(self):
        sibling = self.binary.with_name("publish-newer")
        sibling.write_bytes(b"stale")
        source = self.root / "crates/fai-cli/tests/publish.rs"
        artifact = {"reason": "compiler-artifact", "executable": str(self.binary),
                    "target": {"kind": ["test"], "src_path": str(source)}}
        with patch.object(clients.subprocess, "check_output", return_value=json.dumps(artifact).encode()):
            result = clients.artifacts(self.root, "ci", {"fai-cli::publish": source})
        self.assertEqual(result, {"fai-cli::publish": self.binary})

    def test_ambiguous_compilation_is_rejected(self):
        source = self.root / "crates/fai-cli/tests/publish.rs"
        artifact = {"reason": "compiler-artifact", "executable": str(self.binary),
                    "target": {"kind": ["test"], "src_path": str(source)}}
        both = (json.dumps(artifact) + "\n").encode() * 2
        with patch.object(clients.subprocess, "check_output", return_value=both):
            with self.assertRaisesRegex(ValueError, "two test binaries"):
                clients.artifacts(self.root, "ci", {"fai-cli::publish": source})

    def test_no_host_executable_is_mounted_at_the_compiled_path(self):
        args = clients.command(self.root, self.root / "kit", "fai-cli::publish", self.binary, self.version)
        self.assertIn("--unshare-all", args)
        self.assertIn("--clearenv", args)
        index = args.index(self.compiler)
        self.assertEqual(args[index - 2:index], ["--symlink", clients.CLIENT])

    def test_snapshot_paths_are_relative_to_the_cargo_workspace(self):
        args = clients.command(self.root, self.root / "kit", "fai-tests::cli", self.binary, self.version)
        self.assertEqual(args[args.index("INSTA_WORKSPACE_ROOT") + 1], str(self.root))
        self.assertEqual(args[args.index("INSTA_UPDATE") + 1], "no")

    def test_client_inventory_includes_every_integration_target(self):
        root = Path(__file__).resolve().parents[2]
        lines = (root / "bootstrap/client-cases.txt").read_text(encoding="utf-8").splitlines()
        self.assertEqual(sorted(set(lines)), lines)
        self.assertEqual({"::".join(line.split("::")[:2]) for line in lines}, set(clients.suites(root)))
