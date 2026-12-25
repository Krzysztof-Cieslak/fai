#!/usr/bin/env python3
"""Build standalone Fai tools with the installed SDK and pinned local sources."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SUFFIX = ".exe" if os.name == "nt" else ""
CLIENT_MODULES = (
    "IndexDocument", "IndexView", "TestText", "TestJunit", "TestConsole", "DaemonControl",
    "EditorText", "EditorJson", "CliGrammar", "CliParse", "CliWorkspace", "CliOutput",
    "CliDiagnostics", "CliActions", "PackageRoots", "PackageLayout", "PackageGraph",
    "PackageSearch", "PackageLocked", "PackagePolicy", "PackageProtocol", "PackageReport",
    "PackageCommand", "PackageEdits", "PackagePublication",
)


def sources(root, name):
    compiler = root / "compiler"
    host = compiler / "host"
    if name == "sdk":
        yield from sorted((compiler / "sdk").glob("Sdk*.fai"))
        yield from sorted((compiler / "src/vendor/json").glob("*.fai"))
        yield host / "src/Host.fai"
        yield host / "client/HostFiles.fai"
        yield compiler / "src/tooling/ToolWire.fai"
        yield compiler / "src/tooling/ToolData.fai"
        return
    folders = [compiler / "src/vendor/json", compiler / "src/vendor/semver",
               host / "vendor", host / "src", host / name]
    yield from (path for folder in folders for path in sorted(folder.rglob("*.fai")))
    for module in ("ToolWire", "ToolData"):
        yield compiler / f"src/tooling/{module}.fai"
    if name == "client":
        yield compiler / "src/foundation/SourceLines.fai"
        yield compiler / "src/driver/JsonText.fai"
        for module in CLIENT_MODULES:
            yield compiler / f"src/tooling/{module}.fai"


def stage(root, name, project, *, tests=False, issuer=None):
    """Compose one private package, sharing the compiler's exact vendored modules."""
    host = root / "compiler/host"
    src = project / "src"
    src.mkdir(parents=True)
    version = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    (project / "fai.toml").write_text(
        f'manifest-version = 1\n[package]\nname = "fai-{name}"\nversion = "{version}"\npublish = false\n',
        encoding="utf-8", newline="\n")
    build = f'module Build\n\ninternal version : String\nlet version = {json.dumps(version)}\n'
    if name == "client":
        if not issuer or not re.fullmatch("[a-f0-9]{64}", issuer):
            raise ValueError("expected the native SDK build identity")
        catalog = (root / "docs/ERROR_CODES.md").read_text(encoding="utf-8")
        codes = re.findall(r"^### (FAI[0-9]{4}) ", catalog, re.MULTILINE)
        if not codes or len(set(codes)) != len(codes):
            raise ValueError("empty or duplicate compiler error code")
        build += f'\ninternal issuer : String\nlet issuer = {json.dumps(issuer)}\n'
        build += f'\ninternal codes : List String\nlet codes = {json.dumps(codes, indent=2)}\n'
    (src / "Build.fai").write_text(build, encoding="utf-8", newline="\n")
    main = root / "compiler/sdk/Main.fai" if name == "sdk" else host / f"bin/{name}.fai"
    shutil.copyfile(main, src / "Main.fai")
    for path in sources(root, name):
        if (src / path.name).exists():
            raise ValueError(f"duplicate {name} source: {path.name}")
        shutil.copyfile(path, src / path.name)
    if tests:
        suites = root / "compiler/sdk/tests" if name == "sdk" else host / "tests" / name
        shutil.copytree(suites, project / "tests")
        for source in ("bootstrap/releases/0.2.0.json", "bootstrap/producer.json"):
            shutil.copyfile(root / source, project / Path(source).name)
        if name == "client":
            for source, label in (("compiler", "compiler"), ("samples/published-json", "published")):
                for suffix in ("toml", "lock"):
                    shutil.copyfile(root / source / f"fai.{suffix}", project / f"{label}.{suffix}")
        if name == "installer":
            import release
            for suffix, extension in ((".zip", ".exe"), (".tar.gz", "")):
                release.make_archive(project / ("payload" + suffix), {
                    "bin/fai" + extension: b"executable" * 6554,
                    "LICENSE": b"license", "metadata.json": b"{}",
                })


def build(client, name, destination, *, root=ROOT, tests=False, integration=False, env=None):
    client = Path(client).resolve(strict=True)
    if destination is not None:
        destination = Path(destination).resolve()
        if SUFFIX and destination.suffix != SUFFIX:
            destination = destination.with_suffix(SUFFIX)
        destination.parent.mkdir(parents=True, exist_ok=True)
    issuer = None
    if name == "client":
        issuer = json.loads((client.parent.parent / "candidate.json").read_bytes())["hostToolBuildId"]
    with tempfile.TemporaryDirectory(prefix="fai-host-") as directory:
        project = Path(directory).resolve()
        stage(root, name, project, tests=tests, issuer=issuer)
        command = [client, "--no-daemon", "--no-local", "--offline", "-C", project]
        environment = {**(os.environ if env is None else env), "FAI_CACHE_DIR": str(project / "cache")}
        for key in ("FAI_TOOLCHAIN", "FAI_TOOLCHAIN_DISPATCHED", "FAI_TOOLCHAIN_PROBE"):
            environment.pop(key, None)
        if integration:
            if tests or name != "client":
                raise ValueError("installed integration tests require a separate client project")
            source = root / "compiler/integration"
            shutil.copytree(source / "fixtures", project / "fixtures")
            (project / "tests").mkdir()
            for suite in source.glob("*.fai"):
                shutil.copyfile(suite, project / "tests" / suite.name)
            environment["FAI_HOST_TEST_CLIENT"] = str(client)
        if tests or integration:
            subprocess.run([*command, "fmt", "--check"], cwd=project, env=environment, timeout=180, check=True)
            extra = []
            reports = Path(environment.get("RUNNER_TEMP", project)) / "fai-junit"
            if reports.is_dir():
                label = "installed" if integration else name
                extra = ["--junit", str(reports / f"host-{label}.xml")]
            subprocess.run([*command, "test", "tests", "--deny-focused", "--seed", "42", *extra],
                           cwd=project, env=environment, timeout=2700 if integration else 600, check=True)
            if destination is None:
                return
        subprocess.run([*command, "build", "--out", destination], cwd=project, env=environment,
                       timeout=900, check=True)
    if not destination.is_file():
        raise ValueError(f"missing built {name}: {destination}")
    return destination


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=["installer", "client", "sdk"])
    parser.add_argument("--fai", type=Path, required=True)
    parser.add_argument("--out", type=Path)
    checks = parser.add_mutually_exclusive_group()
    checks.add_argument("--test", action="store_true")
    checks.add_argument("--integration", action="store_true", help="run the installed command and editor scenarios")
    args = parser.parse_args()
    if args.out is None and not args.test and not args.integration:
        parser.error("provide --test, --integration or --out")
    if args.integration and args.name != "client":
        parser.error("--integration needs the client")
    build(args.fai, args.name, args.out, tests=args.test, integration=args.integration)


if __name__ == "__main__":
    main()
