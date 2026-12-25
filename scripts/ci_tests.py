#!/usr/bin/env python3
"""Run independent suites against one verified installation on the current host."""

from concurrent.futures import ThreadPoolExecutor, as_completed
import os
from pathlib import Path
import subprocess
import sys
import time

import ci
import ci_tooling
import cross_os


def archive(profile, directory):
    selection = cross_os.cargo_args() if profile == "cross-os" else []
    return ["cargo", "nextest", "archive", *selection, "--locked", "--cargo-profile", "ci",
            "--profile", profile, "--zstd-level", "1", "--zstd-long",
            "--archive-file", str(directory / f"{profile}.tar.zst")]


def native_tests(linux, client, directory, restored):
    profile = "unit" if linux else "cross-os"
    source = str(directory / f"{profile}.tar.zst")
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    if not restored:
        yield archive(profile, directory)
    extract = ["--extract-to", str(target.resolve().parent), "--extract-overwrite"] if restored else []
    yield ["cargo", "nextest", "run", "--profile", profile, "--archive-file", source, *extract, "--no-tests=fail"]
    launcher = str(directory.parent / ("fai-installer.exe" if os.name == "nt" else "fai-installer"))
    yield [sys.executable, "scripts/host_tools.py", "installer", "--fai", client, "--test", "--out", launcher]
    yield [sys.executable, "scripts/tests/launcher.py", "--fai", client, "--launcher", launcher]
    yield [sys.executable, "scripts/tests/smoke_compiler.py", "--fai", client,
           "--launcher", launcher]
    yield [sys.executable, "scripts/host_tools.py", "client", "--fai", client, "--integration"]
    if linux:
        yield ["sh", "scripts/check-nextest-partition.sh", "ci", source]
        if not restored:
            yield archive("cross-os", directory)
        yield [sys.executable, "scripts/cross_os.py", "verify", "--archives", str(directory)]


def integrations(client, full, tooling, linux):
    if "release" in tooling:
        yield [sys.executable, "scripts/tests/tooling_packaging.py", "--fai", client]
    if full:
        yield [sys.executable, "scripts/tests/filesystem_toolchain.py", "--fai", client]
        yield [sys.executable, "scripts/host_tools.py", "client", "--fai", client, "--test"]
        yield [sys.executable, "scripts/host_tools.py", "sdk", "--fai", client, "--test"]
        yield [sys.executable, "scripts/tests/client_packages.py", "--fai", client]
        yield [sys.executable, "scripts/tests/client_publish.py", "--fai", client]
        yield [sys.executable, "scripts/tests/client_editor.py", "--fai", client]
        yield [sys.executable, "scripts/tests/client_daemon.py", "--fai", client]
        yield [sys.executable, "scripts/tests/client_native.py", "--fai", client]
        yield [sys.executable, "scripts/benchmark.py", "--fai", client, "--test", "test_loop", "--test"]
        if linux:
            yield [sys.executable, "scripts/ci_rust.py", "peer-sources"]
            yield [sys.executable, "scripts/benchmark.py", "--fai", client, "--integration"]
        yield ["cargo", "test", "--locked", "--release", "-p", "fai-runtime", "--lib",
               "migrated_task_reads_the_resuming_threads_context"]
        if linux:
            yield ["cargo", "test", "--locked", "--profile", "ci", "--doc"]


def suites(env, linux):
    ci.validated_selection(env)
    full = env["CI_COMPILER"] == "true"
    tooling = ci_tooling.selection(env["CI_TOOLING"])
    if not full and "release" not in tooling:
        return {}
    client = env["FAI_BOOTSTRAP_TEST_CLIENT"]
    groups = {}
    if full:
        archives = Path(env["RUNNER_TEMP"]) / "native-tests"
        restored = env.get("NATIVE_TESTS_RESTORED") == "true"
        groups["native"] = list(native_tests(linux, client, archives, restored))
        command = [sys.executable, "-u", "scripts/compiler_tests.py", "--group"]
        groups["compiler"] = [[*command, "compiler"]]
        groups["execution"] = [[*command, "execution", *(["--controls"] if linux else [])]]
    groups["integrations"] = list(integrations(client, full, tooling, linux))
    return groups


def run_group(name, commands, output):
    env = os.environ.copy()
    # Allow the other suites to make progress while Cargo or a JIT worker is busy.
    if name == "native":
        env.update(CARGO_BUILD_JOBS="2", NEXTEST_TEST_THREADS="2", FAI_WORKERS="2", RAYON_NUM_THREADS="2")
    else:
        env.update(RAYON_NUM_THREADS="2", FAI_WORKERS="2", CARGO_BUILD_JOBS="1")
        env["FAI_RUNTIME_DIR"] = str(output.parent / name)
    if name in ("compiler", "execution"):
        env["FAI_TEST_DISCOVERY_TIMEOUT_MS"] = "300000"
    start = time.monotonic()
    with output.open("wb") as log:
        for cmd in commands:
            print(f"[{name}] {' '.join(cmd)}", flush=True)
            log.write(("\n$ " + " ".join(cmd) + "\n").encode())
            log.flush()
            timeout = 600 if cmd[1].endswith("_toolchain.py") else None
            started = time.monotonic()
            subprocess.run(cmd, env=env, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=timeout)
            print(f"[{name}] {cmd[1]} completed in {time.monotonic() - started:.1f}s", flush=True)
    return time.monotonic() - start


def run(groups, directory):
    """Keep each group's output together and collect all failures, including parallel ones."""
    if not groups:
        return
    (directory / "fai-junit").mkdir(exist_ok=True)
    if "native" in groups:
        (directory / "native-tests").mkdir(exist_ok=True)
    failures = []
    print("Running in parallel: " + ", ".join(groups), flush=True)
    with ThreadPoolExecutor(max_workers=len(groups)) as pool:
        jobs = {pool.submit(run_group, name, commands, directory / f"{name}.log"): name
                for name, commands in groups.items()}
        for job in as_completed(jobs):
            name = jobs[job]
            try:
                elapsed = job.result()
                outcome = f"passed in {elapsed:.1f}s"
            except (OSError, subprocess.SubprocessError) as error:
                outcome = "failed"
                failures.append(f"{name}: {error}")
            print(f"::group::{name} ({outcome})")
            path = directory / f"{name}.log"
            if path.exists():
                print(path.read_text(encoding="utf-8", errors="replace"))
            print("::endgroup::", flush=True)
            ci.summary(f"- {name}: **{outcome}**")
    if failures:
        raise ValueError("\n".join(failures))


if __name__ == "__main__":
    try:
        run(suites(os.environ, sys.platform == "linux"), Path(os.environ["RUNNER_TEMP"]))
    except (KeyError, OSError, ValueError) as error:
        sys.exit(f"CI: {error}")
