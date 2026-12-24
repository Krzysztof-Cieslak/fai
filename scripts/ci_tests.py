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
import packages


def native_tests(linux, client):
    if linux:
        yield ["cargo", "nextest", "run", "--locked", "--cargo-profile", "ci", "--profile", "unit"]
        yield ["cargo", "test", "--locked", "--profile", "ci", "--doc"]
        yield ["sh", "scripts/check-nextest-partition.sh", "ci"]
        yield [sys.executable, "scripts/cross_os.py", "verify"]
    else:
        yield [sys.executable, "scripts/cross_os.py", "run"]
    yield ["cargo", "test", "--locked", "--release", "-p", "fai-runtime", "--lib",
           "migrated_task_reads_the_resuming_threads_context"]
    yield ["cargo", "build", "--locked", "--profile", "ci", "-p", "fai-installer", "--bin", "fai-installer"]
    yield [sys.executable, "scripts/tests/smoke_compiler.py", "--fai", client, "--launcher", "target/ci/fai-installer"]


def package_tests(checks, client, junit):
    for name in checks:
        package = ["--locked", "-C", "packages", "--package", name]
        yield [client, "fmt", "--check", *package]
        yield [client, "test", *package, "--seed", "42", "--count", "128", "--deny-focused",
               "--junit", str(junit / f"{name}.xml")]
        yield [client, "check", "--no-examples", *package]


def integrations(selected, client, full, tooling):
    if "release" in tooling:
        yield [sys.executable, "scripts/tests/tooling_packaging.py", "--fai", client]
    if full:
        for name in ("json", "web", "filesystem"):
            yield [sys.executable, f"scripts/tests/{name}_toolchain.py", "--fai", client]
    for name in ("process", "llm", "logging", "regex"):
        if name in selected or (name == "llm" and "llm-examples" in selected):
            yield [sys.executable, f"scripts/tests/{name}_toolchain.py", "--fai", client]
    if selected:
        yield [sys.executable, "scripts/package_integrations.py", "--ci", "--fai", client]


def suites(env, linux):
    selected, checks = ci.validated_selection(env.get("SCOPE_RESULT"), env)
    full = env["CI_COMPILER"] == "true"
    client = env["FAI_BOOTSTRAP_TEST_CLIENT"]
    junit = Path(env["RUNNER_TEMP"]) / "fai-junit"
    groups = {}
    if full:
        groups["native"] = list(native_tests(linux, client))
        groups["compiler"] = [[sys.executable, "-u", "scripts/compiler_tests.py",
                               *(["--controls"] if linux else [])]]
    if checks:
        groups["packages"] = list(package_tests(checks, client, junit))
    fixtures = list(integrations(selected, client, full, ci_tooling.selection(env["CI_TOOLING"])))
    if fixtures:
        groups["integrations"] = fixtures
    return groups


def run_group(name, commands, output):
    env = os.environ.copy()
    # Allow the other suites to make progress while Cargo or a JIT worker is busy.
    if name == "native":
        env.update(CARGO_BUILD_JOBS="2", NEXTEST_TEST_THREADS="2")
    else:
        env.update(RAYON_NUM_THREADS="2", FAI_WORKERS="2")
        env["FAI_RUNTIME_DIR"] = str(output.parent / name)
    if name == "compiler":
        env["FAI_TEST_DISCOVERY_TIMEOUT_MS"] = "300000"
    start = time.monotonic()
    with output.open("wb") as log:
        for cmd in commands:
            print(f"[{name}] {' '.join(cmd)}", flush=True)
            log.write(("\n$ " + " ".join(cmd) + "\n").encode())
            log.flush()
            timeout = 600 if cmd[1].endswith("_toolchain.py") else None
            subprocess.run(cmd, env=env, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=timeout)
    return time.monotonic() - start


def run(groups, directory):
    """Keep each group's output together and collect all failures, including parallel ones."""
    if not groups:
        return
    (directory / "fai-junit").mkdir(exist_ok=True)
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
    except (KeyError, OSError, ValueError, packages.PackageError) as error:
        sys.exit(f"CI: {error}")
