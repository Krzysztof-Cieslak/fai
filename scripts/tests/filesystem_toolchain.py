#!/usr/bin/env python3
"""Verify native paths and filesystem scopes through a relocated JIT/AOT compiler."""

import argparse
import errno
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET

from smoke_compiler import relocate


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, required=True)
    args = parser.parse_args()
    compiler = args.fai.resolve()
    if not compiler.exists() and compiler.with_suffix(".exe").exists():
        compiler = compiler.with_suffix(".exe")
    base = Path("/tmp/opencode") if Path("/tmp/opencode").is_dir() else None
    with tempfile.TemporaryDirectory(prefix="fai-filesystem-", dir=base) as temporary:
        root = Path(temporary)
        relocated = relocate(compiler, root / "toolchain")
        shutil.copy2(Path(__file__).parent / "fixtures" / "FilesystemChecks.fai", root / "Main.fai")
        environment = {**os.environ, "CARGO_HOME": str(root / "cargo"), "RUSTUP_HOME": str(root / "rustup")}

        # Path must preserve all native units, but the mounted filesystem may
        # reject some names. Compare Fai with an independent native create probe.
        probe = str(root / "\ud800") if os.name == "nt" else os.fsencode(root) + b"/\xff"
        native_error = 0
        try:
            descriptor = os.open(probe, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        except OSError as error:
            if error.errno not in (errno.EILSEQ, errno.EINVAL) and getattr(error, "winerror", None) != 123:
                raise
            native_error = getattr(error, "winerror", None) or error.errno
        else:
            os.close(descriptor)
            os.unlink(probe)

        def invoke(*arguments):
            result = subprocess.run([str(relocated), "-C", str(root), *arguments], env=environment,
                                    capture_output=True, timeout=180)
            assert result.returncode == 0, (arguments, result.returncode, result.stdout, result.stderr)
            return result.stdout

        invoke("fmt", "--check", "Main.fai", "--no-daemon")
        invoke("check", "Main.fai", "--no-examples", "--no-daemon")
        report = Path(os.environ.get("RUNNER_TEMP", root)) / "fai-junit" / "filesystem.xml"
        invoke("test", "Main.fai", "--count", "128", "--seed", "42", "--no-daemon", "--deny-focused", "--junit", str(report))
        cases = [case for case in ET.parse(report).findall(".//testcase")
                 if case.attrib["name"].startswith('["filesystem integration",')]
        assert len(cases) == 4 and all(
            not any(case.find(tag) is not None for tag in ("failure", "error", "skipped"))
            for case in cases
        ), ET.tostring(ET.parse(report).getroot())
        output = invoke("run", "Main.fai", "--no-daemon", "--", str(root), str(native_error))
        assert output == b"filesystem checks passed\n", output
        binary = root / "filesystem.exe"
        invoke("build", "Main.fai", "--out", str(binary), "--no-daemon")
        result = subprocess.run([str(binary), str(root), str(native_error)], env=environment, capture_output=True, timeout=30)
        assert result.returncode == 0 and result.stdout == b"filesystem checks passed\n", result
        shutil.copy2(Path(__file__).parent / "fixtures" / "SystemChecks.fai", root / "Main.fai")
        source = root / "file with spaces"
        source.write_bytes("λ".encode())
        assert invoke("run", "Main.fai", "--no-daemon", "--", str(source)) == b"ok\n"
        system = root / "system.exe"
        invoke("build", "Main.fai", "--out", str(system), "--no-daemon")
        result = subprocess.run([system, source], env=environment, capture_output=True, timeout=30)
        assert result.returncode == 0 and result.stdout == b"ok\n", result
        assert source.read_bytes() == "λ".encode()
        assert invoke("run", "Main.fai", "--no-daemon", "--", "foreground", str(system)) == b"child\nreturned\n"
        foreground = subprocess.run([system, "foreground", system], env=environment, capture_output=True, timeout=30)
        assert foreground.returncode == 0 and foreground.stdout == b"child\nreturned\n", foreground
        forwarded = subprocess.run([system, "forward", system], env=environment, capture_output=True, timeout=30)
        assert forwarded.returncode == 19 and forwarded.stdout == b"child\n", forwarded
        pipeline = subprocess.run([system, "pipeline", system], env=environment, capture_output=True, timeout=30)
        assert pipeline.returncode == 0 and pipeline.stdout == b"ordered\n", pipeline
        assert invoke("run", "Main.fai", "--no-daemon", "--", "pipeline", str(system)) == b"ordered\n"
        if os.name != "nt":
            invalid = subprocess.run([system, b"\xff"], env=environment, capture_output=True, timeout=30)
            assert invalid.returncode == 3 and not invalid.stderr, invalid
        shutil.copy2(Path(__file__).parent / "fixtures" / "LocalChecks.fai", root / "Main.fai")
        address = f"fai-local-{os.getpid()}" if os.name == "nt" else str(root / "local.sock")
        payload = bytes((0, 255, 10, 128))
        assert invoke("run", "Main.fai", "--no-daemon", "--", address) == payload
        local = root / "local.exe"
        invoke("build", "Main.fai", "--out", str(local), "--no-daemon")
        result = subprocess.run([local, address, "native"], input=payload, env=environment,
                                capture_output=True, timeout=30)
        assert result.returncode == 0 and result.stdout == payload, result
    print("Filesystem native paths, scopes, cancellation and relocated JIT/AOT passed")


if __name__ == "__main__":
    main()
