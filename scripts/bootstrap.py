#!/usr/bin/env python3
"""Build and measure the experimental Fai compiler (Python 3.11+)."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

import compiler
import bootstrap_corpus
import bootstrap_native
import bootstrap_scalar
import bootstrap_functional
import bootstrap_data
import bootstrap_services
import bootstrap_rebuild
import bootstrap_qualification
import bootstrap_sandbox
import bootstrap_verify

ROOT = compiler.ROOT
OUT = ROOT / "target/bootstrap"


class BootstrapError(RuntimeError):
    """A bootstrap precondition or comparison failed."""


def require(condition, message):
    if not condition:
        raise BootstrapError(message)


def write_json(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent,
                                     delete=False) as out:
        json.dump(data, out, sort_keys=True, indent=2)
        out.write("\n")
    os.replace(out.name, path)


def pin(*, native=False):
    data = tomllib.loads((ROOT / "bootstrap/seed.toml").read_text())
    require(data["schema"] == 1 and re.fullmatch(r"[0-9a-f]{40}", data["revision"]),
            "seed requires an exact commit")
    host = compiler.host()[0]
    if native:
        targets = json.loads((ROOT / "scripts/release-targets.json").read_bytes())["targets"]
        require(host in {row["target"] for row in targets}, f"unsupported native seed host: {host}")
        data["target"] = host
    require(data["target"] == host, f"bootstrap requires {data['target']}")
    return data


def verify_sources(root, expected):
    require(compiler.file_digest(root / "Cargo.lock") == expected["lock-sha256"],
            "seed Cargo.lock differs from pin")
    toolchain = tomllib.loads((root / "rust-toolchain.toml").read_text())
    require(toolchain["toolchain"]["channel"] == expected["rust"], "seed Rust version differs")
    packages = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    versions = {p["version"] for p in packages if p["name"] == "cranelift-codegen"}
    require(versions == {expected["cranelift"]}, "seed Cranelift version differs")
    require(compiler.source_id(root) == expected["source-id"], "seed input identity differs")


def verify_binary(binary, expected, profile):
    info = json.loads(subprocess.check_output([binary, "build-info"], cwd=binary.parent,
                                              timeout=30))
    require(info["schemaVersion"] == 1 and info["sourceId"] == expected["source-id"]
            and info["profile"] == profile and info["debugAssertions"] is True
            and info["target"] == expected["target"]
            and info["rustcVersion"].split()[:2] == ["rustc", expected["rust"]],
            "seed executable does not match its pinned inputs and profile")
    for key in ("toolBuildId", "backendBuildId"):
        require(re.fullmatch(r"[0-9a-f]{64}", info[key]), f"invalid {key}")
    return info


def seed(profile, no_build=False, *, native=False):
    """Restore the seed from an immutable revision, independent of the working tree."""
    expected = pin(native=native)
    OUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUT) as tmp:
        source = Path(tmp)
        archive = source / "seed.tar"
        subprocess.run(["git", "archive", "--format=tar", "-o", archive, expected["revision"]],
                       cwd=ROOT, check=True)
        with tarfile.open(archive) as tar:
            tar.extractall(source, filter="data")
        archive.unlink()
        verify_sources(source, expected)
        # Do not download a different build, reuse an installed launcher or resolve
        # an active project's toolchain. The compiler bundle verifies its checksum.
        binary = compiler.ensure(root=source, profile=profile, offline=True, no_build=no_build)
        info = verify_binary(binary, expected, profile)
        bundle = json.loads((binary.parent / "manifest.json").read_text())
        require(info == bundle["buildInfo"], "seed build-info differs from bundle manifest")
        report = {"schemaVersion": 1, "pin": expected, "buildInfo": info,
                  "sha256": compiler.file_digest(binary), "bundle": bundle["identity"]["key"]}
        write_json(OUT / "seed" / profile / "manifest.json", report)
        return binary


def check_package(binary, *, test_profile=None):
    project = ROOT / "compiler"
    command = [binary, "--no-local", "--no-daemon", "--frozen", "-C", project]
    for args in (["fmt", "--check"], ["check", "--no-examples"]):
        subprocess.run([*command, *args], cwd=project, check=True)
    # Never accept a stale executable after a failed build.
    destination = OUT / "stage1"
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination) as tmp:
        candidate = Path(tmp) / "fai-boot"
        subprocess.run([*command, "build", "--bin", "fai-boot", "--out", candidate],
                       cwd=project, check=True)
        for args, response in ((["identify"], {"schemaVersion": 1, "compiler": "fai-boot"}),
                               (["unknown"], {"schemaVersion": 1, "error": "invalid command"})):
            raw = subprocess.check_output([candidate, *args], cwd=tmp, timeout=30)
            require(json.loads(raw) == response, f"unexpected compiler response: {raw!r}")
        if test_profile:
            # The temporary client runs the just-built compiler with the same
            # package boundaries and public report format as an installed kit.
            import bootstrap_portable
            directory = sdk(test_profile)
            metadata = validate_sdk(directory, directory.name, pin()["target"], test_profile)
            files = bootstrap_rebuild.inventory(project / "src")
            client, _ = bootstrap_portable.stage(candidate, Path(tmp) / "kit", directory, metadata,
                                                  rust_tools(test_profile), files)
            bootstrap_verify.run_perceus(client, project / "perceus", Path(tmp))
            print("Running the compiler tests with the private Fai compiler", flush=True)
            cases = bootstrap_verify.run_private_suites(client, project)
        else:
            cases = bootstrap_verify.run_seed_suites(binary, project, Path(tmp))
        print(f"Passed {len(cases):,} named compiler tests", flush=True)
        candidate.replace(destination / candidate.name)
    return destination / "fai-boot"


def rust_tools(profile):
    # Build the tools under the same Cargo feature selection. Their shared
    # dependencies include a large embedded native archive.
    command = ["cargo", "build", "--locked", "--profile", profile, "--message-format",
               "json-render-diagnostics", "-p", "fai-driver", "-p", "fai-tests",
               "-p", "fai-clif-adapter", "--bin", "fai-clif-adapter",
               "--example", "bootstrap_sdk", "--example", "bootstrap_oracle",
               "-p", "fai-cli", "--example", "bootstrap_client"]
    output = subprocess.check_output(command, cwd=ROOT,
                                     env={**os.environ, "FAI_BUILD_PROFILE": profile})
    messages = (json.loads(line) for line in output.splitlines())
    return {m["target"]["name"]: Path(m["executable"]) for m in messages
            if m["reason"] == "compiler-artifact" and m.get("executable")}


def rust_example(name, profile, *args, **kwargs):
    return subprocess.run([rust_tools(profile)[name], *args], cwd=ROOT, check=True, **kwargs)


def current_compiler(profile):
    """Build the independent reference with the same source identity as the SDK."""
    output = subprocess.check_output(
        ["cargo", "build", "--locked", "--profile", profile, "--message-format",
         "json-render-diagnostics", "-p", "fai-cli", "--bin", "fai"], cwd=ROOT,
        env={**os.environ, "FAI_BUILD_PROFILE": profile})
    artifacts = (json.loads(line) for line in output.splitlines())
    binaries = [Path(a["executable"]) for a in artifacts if a.get("reason") == "compiler-artifact"
                and a["target"]["name"] == "fai" and a.get("executable")]
    require(len(binaries) == 1, "expected a single reference compiler")
    return binaries[0]


def contents(directory):
    entries = {}
    for path in sorted(directory.rglob("*")):
        require(not path.is_symlink(), f"unexpected SDK symlink: {path}")
        if not path.is_dir() and path != directory / "manifest.json":
            require(path.is_file(), f"invalid SDK entry: {path}")
            entries[path.relative_to(directory).as_posix()] = compiler.file_digest(path)
    return entries


def validate_sdk(directory, identity, target, profile):
    manifest = directory / "manifest.json"
    require(not directory.is_symlink() and not manifest.is_symlink()
            and compiler.file_digest(manifest) == identity, "SDK manifest identity differs")
    data = json.loads(manifest.read_bytes())
    build = data["compiler"]
    require(data["schemaVersion"] == 1 and data["runtimeAbiVersion"] == 1
            and build["target"] == target and build["profile"] == profile
            and data["allocationCounters"] is (profile != "release"), "incompatible runtime SDK")
    files = contents(directory)
    require(files == data["files"], "SDK file checksums differ")
    archive = "fai_runtime.lib" if target.endswith("-windows-msvc") else "libfai_runtime.a"
    require(data.get("archive", archive) == archive, "SDK runtime archive differs from host")
    for name in ["runtime-abi.json", "std/core/Prelude.fai", "lib/" + archive,
                 *("lib/" + lib for lib in build["nativeLibraries"])]:
        require(name in files, f"SDK missing {name}")
    return data


def link_probe(sdk, metadata):
    """Link after moving the SDK, without consulting Rust tooling or its build tree."""
    cc = shutil.which(os.environ.get("CC", "cc"))
    require(cc, "native linker driver unavailable")
    with tempfile.TemporaryDirectory(dir=OUT) as tmp:
        env = {**os.environ, "CARGO_HOME": tmp, "RUSTUP_HOME": tmp}
        probe = ROOT / "bootstrap/link_probe.c"
        command = [cc, probe, sdk / "lib/libfai_runtime.a", "-o", Path(tmp) / "test",
                   "-Wl,--gc-sections", f"-L{sdk / 'lib'}", *metadata["nativeFlags"]]
        subprocess.run(command, cwd=tmp, check=True, env=env, timeout=90)
        subprocess.run([Path(tmp) / "test"], cwd=tmp, check=True, env=env, timeout=10)
        return {"path": cc, "version": subprocess.check_output(
            [cc, "--version"], text=True, timeout=10).splitlines()[0]}


def sdk(profile):
    """Export the current runtime independently of the older seed that builds the compiler."""
    target = pin()["target"]
    parent = OUT / "sdk"
    parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=parent) as tmp:
        stage = Path(tmp) / "export"
        metadata = json.loads(rust_example("bootstrap_sdk", profile, stage,
                                           stdout=subprocess.PIPE).stdout)
        require(metadata["compiler"]["sourceId"] == compiler.source_id(),
                "compiler sources changed during SDK export")
        metadata["files"] = contents(stage)
        write_json(stage / "manifest.json", metadata)
        identity = compiler.file_digest(stage / "manifest.json")
        directory = parent / identity
        with compiler.bundle_lock(parent, identity):
            if not directory.exists():
                stage.rename(directory)
            validated = validate_sdk(directory, identity, target, profile)
            linker = link_probe(directory, validated)
        write_json(OUT / "reports" / f"sdk-{profile}.json",
                   {"schemaVersion": 1, "sdk": identity, "linker": linker})
    return directory


def reference(profile, paths):
    files = sorted(set(paths)) if paths else bootstrap_corpus.discover(ROOT)
    reports = OUT / "reports"
    reports.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=reports) as tmp:
        path = Path(tmp) / "syntax.jsonl"
        inputs = "".join(json.dumps(name) + "\n" for name in files)
        with path.open("wb") as output:
            rust_example("bootstrap_oracle", profile, "syntax",
                         input=inputs.encode(), stdout=output)
        features = {}
        with path.open(encoding="utf-8") as observations:
            for name, row in zip(files, bootstrap_corpus.observations(observations), strict=True):
                require(row["path"] == name and row["sha256"] == compiler.file_digest(ROOT / name),
                        f"missing or changed input: {name}")
                tree = row["observation"]["tree"]
                features[name] = {
                    arena: dict(Counter(node[0] for _, node in tree[arena]))
                    for arena in ("items", "expressions", "patterns", "types")
                }
        write_json(reports / "features.json", {"schemaVersion": 1, "files": features})
        return path.replace(reports / path.name)


def validate_controls(rows):
    cases = {}
    for row in rows:
        key = row["case"], row["input"]
        modes = cases.setdefault(key, {})
        require(row["mode"] not in modes, f"duplicate control for {key}")
        modes[row["mode"]] = row
    require({case for case, _ in cases} == {"UniqueList", "SharedList", "Fusion", "Scalars"},
            "incomplete allocation workloads")
    for key, modes in cases.items():
        control = {"Fusion": "no-fusion", "Scalars": "no-scalar-replacement"}.get(key[0], "no-reuse")
        require(set(modes) == {"enabled", control, "restored"}, f"incomplete controls for {key}")
        require(len({(row["source"], row["answer"]) for row in modes.values()}) == 1,
                f"control changed source or answer for {key}")
        enabled = modes["enabled"]["allocations"]
        require(enabled == modes["restored"]["allocations"] < modes[control]["allocations"],
                f"missing or unstable allocation savings for {key}")


def report(profile, action):
    data = json.loads(rust_example("bootstrap_oracle", profile, action,
                                   stdout=subprocess.PIPE).stdout)
    require(data["schemaVersion"] == 1 and data["compiler"]["sourceId"] == compiler.source_id(),
            "incompatible reference compiler")
    if action == "baseline":
        validate_controls(data["jitControls"])
    destination = OUT / "reports" / f"{action}.json"
    write_json(destination, data)
    return destination


def syntax(profile, paths, candidate):
    files = sorted(set(paths)) if paths else bootstrap_corpus.discover(ROOT)
    if not paths:
        files = sorted(files + bootstrap_corpus.generate(ROOT, OUT / "cases"))
    expected = reference(profile, files)
    actual = expected.with_name("candidate.jsonl")
    bootstrap_corpus.run_candidate(ROOT, candidate, files, actual)
    count = bootstrap_corpus.compare(expected, actual)
    formatted = bootstrap_corpus.check_formatting(ROOT, candidate, actual)
    print(f"{count} matching syntax observations; {formatted} formatting round trips")


def native(profile, candidate):
    tools = rust_tools(profile)
    directory = sdk(profile)
    metadata = validate_sdk(directory, directory.name, pin()["target"], profile)
    linker = json.loads((OUT / "reports" / f"sdk-{profile}.json").read_text())["linker"]
    result = bootstrap_native.run(ROOT, OUT, candidate, tools["fai-clif-adapter"],
                                  directory, metadata, linker["path"], tools["bootstrap_oracle"])
    result["linker"] = linker
    path = OUT / "reports/native.json"
    write_json(path, result)
    print(path)


def programs(action, profile, candidate, reference):
    tools = rust_tools(profile)
    adapter = tools["fai-clif-adapter"]
    directory = sdk(profile)
    metadata = validate_sdk(directory, directory.name, pin()["target"], profile)
    linker = json.loads((OUT / "reports" / f"sdk-{profile}.json").read_text())["linker"]
    inputs = ROOT, OUT, candidate, adapter, directory, metadata, linker, reference
    if action == "services":
        result = bootstrap_services.run(*inputs, tools["bootstrap_oracle"])
    elif action == "data":
        result = bootstrap_data.run(*inputs, tools["bootstrap_oracle"])
    elif action == "functional":
        result = bootstrap_functional.run(*inputs, tools["bootstrap_oracle"])
    else:
        result = bootstrap_scalar.run(*inputs)
    path = OUT / "reports" / f"{action}.json"
    write_json(path, result)
    print(path)


def rebuild_inputs(profile, no_build):
    binary = seed(profile, no_build)
    manifest = json.loads((OUT / "seed" / profile / "manifest.json").read_bytes())
    adapter = rust_tools(profile)["fai-clif-adapter"]
    kit = sdk(profile)
    metadata = validate_sdk(kit, kit.name, pin()["target"], profile)
    bootstrap_data.validate_layout(json.loads((kit / "runtime-abi.json").read_bytes()))
    linker = json.loads((OUT / "reports" / f"sdk-{profile}.json").read_text())["linker"]
    # PATH can select the /bin alias of /usr/bin across boots. Preserve
    # the driver basename and the exact binary in the linker inventory.
    linker["path"] = str(bootstrap_sandbox.system_file(linker["path"]))
    return binary, manifest, adapter, kit, metadata, linker


def rebuild(profile, no_build):
    inputs = rebuild_inputs(profile, no_build)
    report = bootstrap_rebuild.create(ROOT, OUT, *inputs)
    destination = OUT / "reports" / f"self-build-{profile}.json"
    write_json(destination, report)
    print(destination)


def qualification(profile, no_build, part):
    seed_exe, manifest, adapter, kit, metadata, linker = rebuild_inputs(profile, no_build)
    report = bootstrap_qualification.read(OUT / "reports" / f"self-build-{profile}.json")
    inputs, binaries, baseline = bootstrap_rebuild.restore(
        ROOT, OUT, manifest, adapter, kit, metadata, linker, report)
    oracle = rust_tools(profile)["bootstrap_oracle"]
    bootstrap_qualification.run(ROOT, OUT, report, profile, part, seed_exe, inputs, binaries,
                                baseline, oracle)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["seed", "check", "sdk", "reference", "compare",
                                            "inventory", "baseline", "syntax", "native", "queries",
                                            "scalar", "functional", "data", "services", "self-build",
                                            "qualify"])
    parser.add_argument("files", nargs="*", help="Fai sources for reference, two reports for compare")
    parser.add_argument("--profile", choices=compiler.PROFILES, default="ci")
    parser.add_argument("--no-build", action="store_true", help="require a cached seed")
    parser.add_argument("--fai", type=Path, help="check the private package with another compiler")
    parser.add_argument("--test-with-candidate", action="store_true",
                        help="run compiler tests once using the newly built Fai compiler and current SDK")
    parser.add_argument("--candidate", type=Path, help="already checked fai-boot executable")
    parser.add_argument("--part", choices=[*bootstrap_qualification.PARTS, "summary"],
                        help="run one qualification check or revalidate all recorded evidence")
    args = parser.parse_args()
    if args.test_with_candidate and args.action != "check":
        parser.error("--test-with-candidate requires check")
    if args.part and args.action != "qualify":
        parser.error("--part requires qualify")
    if args.fai and args.action not in {"check", "queries", "scalar", "functional", "data", "services"}:
        parser.error("--fai requires check, queries, scalar, functional, data or services")
    if args.candidate and args.action not in {"syntax", "native", "scalar", "functional", "data", "services"}:
        parser.error("--candidate requires syntax, native, scalar, functional, data or services")
    if args.action in {"syntax", "native"}:
        if args.action == "native" and args.files:
            parser.error("unexpected file arguments")
        candidate = (args.candidate.resolve(strict=True) if args.candidate else
                     check_package(seed(args.profile, args.no_build)))
        if args.action == "syntax":
            syntax(args.profile, args.files, candidate)
        else:
            native(args.profile, candidate)
        return
    if args.action == "compare":
        if len(args.files) != 2:
            parser.error("compare requires reference.jsonl and candidate.jsonl")
        count = bootstrap_corpus.compare(*map(Path, args.files))
        print(f"{count} matching syntax observations")
        return
    if args.action == "reference":
        print(reference(args.profile, args.files))
        return
    if args.files:
        parser.error("unexpected file arguments")
    if args.action == "self-build":
        rebuild(args.profile, args.no_build)
        return
    if args.action == "qualify":
        qualification(args.profile, args.no_build, args.part)
        return
    if args.action == "sdk":
        print(sdk(args.profile))
        return
    if args.action in {"inventory", "baseline"}:
        print(report(args.profile, args.action))
        return
    if args.action in {"data", "services"}:
        candidate = (args.candidate.resolve(strict=True) if args.candidate else
                     check_package(seed(args.profile, args.no_build)))
        reference = args.fai.resolve(strict=True) if args.fai else current_compiler(args.profile)
        programs(args.action, args.profile, candidate, reference)
        return
    binary = args.fai.resolve(strict=True) if args.fai else seed(args.profile, args.no_build)
    if args.action in {"scalar", "functional"}:
        candidate = args.candidate.resolve(strict=True) if args.candidate else check_package(binary)
        programs(args.action, args.profile, candidate, binary)
        return
    if args.action == "queries":
        path = OUT / "reports/queries.json"
        write_json(path, bootstrap_native.queries(ROOT, OUT, binary))
        print(path)
        return
    if args.action == "check":
        print(check_package(binary, test_profile=args.profile if args.test_with_candidate else None))
    else:
        print(binary)


if __name__ == "__main__":
    try:
        main()
    except (BootstrapError, compiler.BundleError, KeyError, OSError, ValueError, tarfile.TarError,
            subprocess.SubprocessError) as error:
        print(f"bootstrap: {error}", file=sys.stderr)
        sys.exit(1)
