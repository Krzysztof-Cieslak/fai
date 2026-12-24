#!/usr/bin/env python3
"""Run package contracts and integrations with the installed Fai release."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import packages


def selection(encoded, catalog):
    names = json.loads(encoded)
    if (not isinstance(names, list) or not all(isinstance(name, str) for name in names)
            or packages.affected(catalog, names, dependents=False) != names):
        raise ValueError("invalid or unordered package selection")
    return names


def package_tests(checks, client, junit):
    for name in checks:
        package = ["--locked", "--package", name]
        yield [client, "fmt", "--check", *package]
        yield [client, "test", *package, "--seed", "42", "--count", "128", "--deny-focused",
               "--junit", str(junit / f"{name}.xml")]
        yield [client, "check", "--no-examples", *package]


def integrations(selected, client):
    for name in ("json", "web", "process", "llm", "logging", "regex"):
        if name in selected or (name == "llm" and "llm-examples" in selected):
            yield [sys.executable, f"ci/fixtures/{name}_toolchain.py", "--fai", client]
    if selected:
        yield [sys.executable, "ci/integrations.py", "--no-dependents", "--fai", client, *selected]


def validate_workspace(root, client):
    if not (root / packages.MANIFEST).exists():
        if (root / "fai.lock").exists():
            raise packages.PackageError("package workspace lock requires a fai.toml manifest")
        return
    subprocess.run([client, "resolve", "--locked"], cwd=root, check=True)


def execute(name, commands, directory):
    env = {**os.environ, "FAI_RUNTIME_DIR": str(directory / name)}
    for command in commands:
        print(f"[{name}] {' '.join(command)}", flush=True)
        timeout = 600 if command[1].endswith("_toolchain.py") else None
        subprocess.run(command, cwd=packages.ROOT, check=True, env=env, timeout=timeout)


def run(env, client, directory):
    catalog = packages.discover()
    selected = selection(env["CI_PACKAGES"], catalog)
    checks = selection(env["CI_PACKAGE_CHECKS"], catalog)
    if not set(checks) <= set(selected):
        raise ValueError("inconsistent package check selection")
    validate_workspace(packages.ROOT, client)
    junit = directory / "fai-junit"
    junit.mkdir(exist_ok=True)
    with ThreadPoolExecutor(max_workers=2) as pool:
        contracts = pool.submit(execute, "contracts", package_tests(checks, client, junit), directory)
        fixtures = pool.submit(execute, "integrations", integrations(selected, client), directory)
        contracts.result()
        fixtures.result()


if __name__ == "__main__":
    binary = shutil.which("fai")
    if not binary:
        sys.exit("install the pinned Fai release before running the package suites")
    run(os.environ, binary, Path(os.environ["RUNNER_TEMP"]))
