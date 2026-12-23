#!/usr/bin/env python3
"""Build and exercise the private candidate on a native release host."""

import argparse
from functools import cache
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import time
import tomllib
import zipfile

import bootstrap
import bootstrap_compatibility as compatibility
import bootstrap_data
from bootstrap_native import check, tool_identity
import bootstrap_rebuild as rebuild
import bootstrap_verify as verify
import bootstrap_workspace as workspace
import compiler
import release


ROOT = compiler.ROOT
OUT = bootstrap.OUT
SUFFIX = ".exe" if os.name == "nt" else ""
CI_HOSTS = frozenset({
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
})


@cache
def release_targets():
    """Explicit local builds and object checks support every release target."""
    return {item["target"]: item for item in release.config(ROOT)["targets"]}


def targets():
    """Scheduling and report verification use the same native CI hosts."""
    hosts = {key: row for key, row in release_targets().items() if key in CI_HOSTS}
    check(hosts.keys() == CI_HOSTS, "missing native CI host in the release target catalog")
    return hosts


def configure(expected):
    host = compiler.host()[0]
    check(host == expected and host in release_targets(), f"expected native host {expected}, got {host}")
    os.environ.update(release.release_environment(host, release_targets()[host]["deploymentTarget"]))
    os.environ["FAI_BUILD_PROFILE"] = "ci"
    os.environ["CARGO_INCREMENTAL"] = "0"
    os.environ.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
    os.environ["FAI_CACHE_DIR"] = str(OUT / "host-cache")
    os.environ["FAI_TEST_TIMEOUT_MS"] = "120000"
    os.environ["FAI_TEST_DISCOVERY_TIMEOUT_MS"] = "120000"
    if os.name == "nt":
        os.environ["FAI_LINKER"] = os.environ[f"CARGO_TARGET_{host.upper().replace('-', '_')}_LINKER"]
    return host


def command(args, *, cwd=ROOT, timeout=900, status=0, env=None):
    response = subprocess.run(args, cwd=cwd, capture_output=True, timeout=timeout, env=env)
    check(response.returncode == status, f"{args[:6]}: expected exit {status}, got "
          f"{response.returncode}: {response.stderr[-1200:]!r} {response.stdout[:700]!r}")
    return response


def native_tools():
    names = {"fai", "fai-clif-adapter", "bootstrap_sdk", "bootstrap_client"}
    args = ["cargo", "build", "--locked", "--profile", "ci", "--message-format",
            "json-render-diagnostics", "-p", "fai-cli", "--bin", "fai", "--example",
            "bootstrap_client", "-p", "fai-driver", "--example", "bootstrap_sdk",
            "-p", "fai-clif-adapter", "--bin", "fai-clif-adapter"]
    env = {**os.environ, "CARGO_PROFILE_CI_DEBUG": "0"}
    raw = subprocess.check_output(args, cwd=ROOT, timeout=3600, env=env)
    tools = {row["target"]["name"]: Path(row["executable"]) for row in map(json.loads, raw.splitlines())
             if row.get("reason") == "compiler-artifact" and row.get("executable")}
    check(tools.keys() >= names, "missing private host tools")
    return {name: rebuild.regular(tools[name]) for name in names}


def freeze_tools(directory, tools):
    """Give the entire comparison its own copies of Cargo's replaceable executable paths."""
    directory.mkdir()
    frozen = {name: directory / path.name for name, path in tools.items()}
    expected = {name: compiler.file_digest(path) for name, path in tools.items()}
    for name, path in tools.items():
        shutil.copy2(path, frozen[name])
    for name, path in tools.items():
        check(compiler.file_digest(path) == expected[name] == compiler.file_digest(frozen[name]),
              f"{name} changed during tool selection")
    return frozen


def export(directory, tools, target):
    stage = directory / "kit"
    data = json.loads(command([tools["bootstrap_sdk"], stage]).stdout)
    current = json.loads(command([tools["fai"], "build-info"]).stdout)
    check(data["compiler"] == current and current["sourceId"] == compiler.source_id(),
          "different compiler and SDK inputs")
    data["files"] = bootstrap.contents(stage)
    bootstrap.write_json(stage / "manifest.json", data)
    digest = compiler.file_digest(stage / "manifest.json")
    kit = directory / digest
    stage.rename(kit)
    verified = bootstrap.validate_sdk(kit, digest, target, "ci")
    bootstrap_data.validate_layout(json.loads((kit / "runtime-abi.json").read_bytes()))
    return kit, verified


def compiler_one(seed, sources, folder):
    executable = folder / ("compiler-1" + SUFFIX)
    env = {**os.environ, "FAI_CACHE_DIR": str(folder / "seed-cache")}
    command([seed, "--no-daemon", "--no-local", "--frozen", "-C", sources,
             "build", "--bin", "fai-boot", "--out", executable], env=env)
    return rebuild.regular(executable)


def build_args(producer, tools, sdk, metadata, target, folder, files):
    _, identity = tool_identity(producer, tools["fai-clif-adapter"], sdk)
    linker = (os.environ.get("FAI_LINKER") if target.endswith("-msvc") else
              shutil.which(os.environ.get("CC", "cc")))
    check(linker and Path(linker).is_file(), "missing host linker")
    args = [producer, "program", "--target", target, "build", "default", tools["fai-clif-adapter"],
            identity, folder / "cache", folder / "work", linker, sdk, *metadata["nativeFlags"],
            "--", *files]
    return args, identity, Path(linker)


def object_bytes(target, data):
    check(target in release_targets(), f"unsupported object target: {target}")
    arm = target.startswith("aarch64-")
    if target.endswith("-msvc"):
        return (len(data) >= 20 and data[:2] == (b"\x64\xaa" if arm else b"\x64\x86")
                and data[2:4] != b"\0\0" and data[16:18] == b"\0\0")
    if target.endswith("-darwin"):
        cpu = b"\x0c" if arm else b"\x07"
        return (len(data) >= 32 and data[:8] == b"\xcf\xfa\xed\xfe" + cpu + b"\x00\x00\x01"
                and data[12:16] == b"\x01\x00\x00\x00")
    return len(data) >= 64 and data[:6] == b"\x7fELF\x02\x01" and data[16:20] == (
        b"\x01\x00\xb7\x00" if arm else b"\x01\x00\x3e\x00")


def compare_inputs(row, target, folder, identity):
    objects = {}
    check(row.get("ok") and not row["diagnostics"], f"compiler failed: {str(row)[:800]}")
    for item in row["objects"]:
        name = item["name"]
        check(not item["memory"] and not item["hit"] and name not in objects,
              f"unexpected cache hit or duplicate: {name}")
        file = rebuild.regular(Path(item["object"]))
        leaf = "result.obj" if target.endswith("-msvc") else "result.o"
        expected = folder / "work" / "0" / str(len(objects)) / leaf
        check(file.resolve(strict=True) == expected and file == expected, f"unexpected object path: {file}")
        batch = rebuild.regular(file.with_name("batch.json"))
        wire = batch.read_bytes()
        info = json.loads(wire)
        obj = file.read_bytes()
        check(info["version"] == 1 and info["target"] == target
              and info["settings"] == {"optLevel": "speed", "pic": target != "aarch64-pc-windows-msvc"}
              and object_bytes(target, obj), f"{name}: wrong machine object or request")
        key = hashlib.sha256(b'["fai-object-v1","' + identity.encode() + b'",' + wire + b"]").hexdigest()
        check(item["key"] == key, f"{name}: inconsistent batch identity")
        cache = rebuild.regular(folder / "cache" / key)
        check(cache.read_bytes() == hashlib.sha256(key.encode() + obj).digest() + obj,
              f"{name}: cache entry differs from emitted object")
        response = json.loads(item["adapter"])
        check(response["ok"] and response["objectBytes"] == len(obj)
              and response["version"] == 1 and response["inputBytes"] == batch.stat().st_size,
              f"{name}: adapter did not confirm output")
        objects[name] = {"instructions": compiler.file_digest(batch), "object": compiler.file_digest(file),
                         "abi": info["functions"][0]["signature"], "exports": response["symbols"]}
    check(list(objects) == sorted(objects) and {"$launcher", "Main.runtime", "Main.main"} <= objects.keys()
          and row["signatures"].keys() == row["locals"].keys(),
          "missing or unordered native program")
    return objects


def generation(producer, tools, sdk, metadata, target, root, sources, label):
    folder = root / label
    folder.mkdir()
    files = [sources / p.removeprefix("/src/") for p in rebuild.source_args(rebuild.inventory(sources))]
    args, identity, linker = build_args(producer, tools, sdk, metadata, target, folder, files)
    linker_digest = compiler.file_digest(linker)
    start = time.perf_counter_ns()
    result = command(args, cwd=folder)
    elapsed = time.perf_counter_ns() - start
    check(not result.stderr, f"compiler stderr: {result.stderr[:500]!r}")
    (folder / "build.json").write_bytes(result.stdout)
    row = json.loads(result.stdout)
    objects = compare_inputs(row, target, folder, identity)
    output = rebuild.regular(Path(row["program"]))
    check(output.resolve() == folder / "work" / "0" / ("program" + SUFFIX),
          "executable outside build directory")
    snapshot = folder / "core.json"
    with snapshot.open("wb") as stream:
        subprocess.run([producer, "program", "--target", target, "snapshot", "default", sdk, *files],
                       cwd=folder, stdout=stream, timeout=900, check=True)
    core = rebuild.snapshot(snapshot, objects)
    check(json.loads(command([output, "identify"], cwd=folder).stdout) ==
          {"schemaVersion": 1, "compiler": "fai-boot"}, "new compiler did not start")
    inputs, observed = tool_identity(producer, tools["fai-clif-adapter"], sdk)
    check(observed == identity, "producer or adapter changed during the build")
    check(compiler.file_digest(linker) == linker_digest, "linker changed during the build")
    report = {
        "producer": inputs["compiler"], "target": target, "sdk": sdk.name,
        "executable": compiler.file_digest(output), "objects": objects, "snapshot": core,
        "observations": {k: rebuild.digest(row[k]) for k in ("signatures", "locals", "work")},
        "elapsedNs": elapsed, "args": list(map(str, args)),
        "linker": linker_digest, "adapter": inputs["adapter"],
    }
    rebuild.write(folder / "generation.json", report)
    print(f"{label}: {len(objects)} objects, {report['executable']}", flush=True)
    return output, report


def identical(second, third):
    check(third["producer"] == second["executable"], "incorrect native producer")
    for key in ("target", "sdk", "adapter", "linker", "observations", "snapshot", "objects", "executable"):
        check(second[key] == third[key], f"native generations differ: {key}")


SEMANTIC_DIGESTS = {"signatures", "locals", "reachable", "typed", "owned", "representations"}


def semantics(generation):
    """Preserve the target-independent portion of every linked definition."""
    entries = generation["snapshot"]["definitions"]
    check(set(entries) | {"$launcher"} == set(generation["objects"]) and "$launcher" not in entries,
          "incomplete semantic inventory")
    return {
        "definitions": len(entries),
        "blocks": sum(item["blocks"] for item in entries.values()),
        "signatures": generation["observations"]["signatures"],
        "locals": generation["observations"]["locals"],
        "reachable": rebuild.digest(sorted(entries)),
        **{name: rebuild.digest({key: value[name] for key, value in entries.items()})
           for name in ("typed", "owned", "representations")},
    }


def package_results(folder, observations, generation):
    """The packaged producer must infer the same program as the direct rebuild."""
    products = json.loads(rebuild.regular(folder / "package-products.json").read_bytes())
    check(set(products) == {"rust", "fai"}, "missing compiler package products")
    checks = json.loads(rebuild.regular(folder / "compiler-package-self-check.json").read_bytes())
    comparison = observations["compiler-package-self-check"]
    check(checks["reference"] == checks["candidate"] and rebuild.digest(checks["candidate"]) == comparison,
          "different compiler package results")
    for key in ("signatures", "locals"):
        check(rebuild.digest(checks["candidate"][key]) == generation["observations"][key],
              f"package and direct compiler {key} differ")
    return products


def pack(root, inventory, archive):
    """Use fixed file order, timestamps and modes independent of local extraction."""
    with zipfile.ZipFile(archive, "x", zipfile.ZIP_DEFLATED) as zipped:
        for path in sorted(inventory):
            info = zipfile.ZipInfo(path, date_time=(1980, 1, 1, 0, 0, 0))
            mode = 0o755 if path.startswith(("bin/", "libexec/")) else 0o644
            info.external_attr = (stat.S_IFREG | mode) << 16
            info.create_system = 3
            info.compress_type = zipfile.ZIP_DEFLATED
            with rebuild.regular(root / path).open("rb") as source, zipped.open(info, "w") as sink:
                shutil.copyfileobj(source, sink, length=1 << 20)


def stage(executable, root, sdk, metadata, tools, inputs):
    """Give a newly built compiler its own client, native dependencies and cache identity."""
    (root / "bin").mkdir(parents=True)
    (root / "libexec").mkdir()
    shutil.copy2(tools["bootstrap_client"], root / "bin" / ("fai" + SUFFIX))
    shutil.copy2(executable, root / "libexec" / ("fai-compiler" + SUFFIX))
    shutil.copy2(tools["fai-clif-adapter"], root / "libexec" / ("fai-clif-adapter" + SUFFIX))
    shutil.copytree(sdk, root / "sdk")
    manifest = {"schemaVersion": 1, "target": metadata["compiler"]["target"],
                 "hostToolBuildId": metadata["compiler"]["toolBuildId"],
                 "client": compiler.file_digest(tools["bootstrap_client"]),
                 "sources": rebuild.digest([metadata["compiler"]["sourceId"], inputs]),
                 "compiler": compiler.file_digest(executable),
                 "adapter": compiler.file_digest(tools["fai-clif-adapter"]),
                 "sdk": compiler.file_digest(sdk / "manifest.json")}
    rebuild.write(root / "candidate.json", manifest)
    return root / "bin" / ("fai" + SUFFIX), manifest


def assemble(executable, directory, sdk, metadata, tools, inputs):
    """A private candidate never becomes the installed default or an available release."""
    root = directory / "bundle"
    _, manifest = stage(executable, root, sdk, metadata, tools, inputs)
    check(manifest["sdk"] == sdk.name, "SDK identity changed during packaging")
    inventory = rebuild.inventory(root)
    archive = directory / "candidate.zip"
    pack(root, inventory, archive)
    shutil.rmtree(root)
    installed = directory / "relocated candidate"
    with zipfile.ZipFile(archive) as zipped:
        check(len(zipped.namelist()) == len(inventory) and set(zipped.namelist()) == inventory.keys(),
              "candidate archive inventory mismatch")
        zipped.extractall(installed)
    check(rebuild.inventory(installed) == inventory, "candidate archive contents differ")
    for sub in ("bin", "libexec"):
        for file in (installed / sub).iterdir():
            file.chmod(0o755)
    repacked = directory / "repacked.zip"
    pack(installed, inventory, repacked)
    check(compiler.file_digest(repacked) == compiler.file_digest(archive),
          "repacking the relocated candidate changed its archive")
    repacked.unlink()
    return installed / "bin" / ("fai" + SUFFIX), manifest


def recovery(cli, reference):
    info = json.loads(command([cli, "build-info"]).stdout)
    rust = json.loads(command([reference, "build-info"]).stdout)
    check(info["toolBuildId"] != rust["toolBuildId"] and info["target"] == rust["target"],
          "candidate and reference daemon identities are not isolated")
    source = cli.parent.parent / "sdk/std/core/Prelude.fai"
    original = source.read_bytes()
    try:
        source.write_bytes(original + b"// drift\n")
        invalid = command([cli, "build-info"], status=3)
        check(b"checksum mismatch" in invalid.stderr, "candidate accepted an altered SDK")
        check(json.loads(command([reference, "build-info"]).stdout) == rust,
              "candidate failure affected the reference")
    finally:
        source.write_bytes(original)
    extra = source.with_name("Unlisted.fai")
    try:
        extra.write_bytes(b"module Unlisted\n")
        invalid = command([cli, "build-info"], status=3)
        check(b"undeclared SDK input" in invalid.stderr, "candidate accepted an unlisted SDK input")
    finally:
        extra.unlink(missing_ok=True)
    image = cli.parent.parent / "libexec" / ("fai-compiler" + SUFFIX)
    unavailable = image.with_name("saved-compiler" + SUFFIX)
    image.rename(unavailable)
    try:
        invalid = command([cli, "check", "--no-examples"], status=3)
        check(b"missing regular file" in invalid.stderr, "missing compiler silently selected a fallback")
    finally:
        unavailable.rename(image)
    check(json.loads(command([cli, "build-info"]).stdout) == info, "candidate did not recover")
    return info


def source_revision(root):
    """Keep local edits and untracked sources out of revision-labelled evidence."""
    commit = rebuild.history(root)
    changes = subprocess.check_output(["git", "status", "--porcelain", "-z"], cwd=root)
    check(not changes, "native qualification requires a clean committed checkout")
    if os.environ.get("GITHUB_ACTIONS") == "true":
        check(commit == os.environ.get("BOOTSTRAP_REVISION"), "checkout differs from requested source")
    return commit


def run(target, no_build):
    host = configure(target)
    commit = source_revision(ROOT)
    folder = rebuild.new_run(OUT, "native")
    print(f"Native artifacts: {folder}", flush=True)
    seed = bootstrap.seed("ci", no_build, native=True)
    pin = json.loads((OUT / "seed/ci/manifest.json").read_bytes())
    tools = freeze_tools(folder / "host-tools", native_tools())
    selected = {name: compiler.file_digest(path) for name, path in tools.items()}
    kit, metadata = export(folder, tools, host)
    group = folder / "compiler"
    files = rebuild.copy_sources(ROOT, group / "src")
    for name in ("fai.toml", "fai.lock", "bench/QueryWork.fai"):
        (group / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / "compiler" / name, group / name)
    first = compiler_one(seed, group, folder)
    second, a = generation(first, tools, kit, metadata, host, folder, group / "src", "two")
    check(a["producer"] == compiler.file_digest(first), "generation two had a different producer")
    third, b = generation(second, tools, kit, metadata, host, folder, group / "src", "three")
    identical(a, b)
    check(rebuild.inventory(group / "src") == files, "compiler source changed while building")
    check(bootstrap.validate_sdk(kit, kit.name, host, "ci") == metadata, "runtime SDK changed")
    cli, manifest = assemble(third, folder, kit, metadata, tools, files)
    info = recovery(cli, tools["fai"])
    for name, (expected, _) in verify.CASES.items():
        fixture = ROOT / f"bootstrap/fixtures/qualification/{name}.fai"
        verify.seed_run(seed, fixture, expected)
        verify.seed_run(cli, fixture, expected)
        output = folder / (name + SUFFIX)
        command([cli, "--offline", "--no-daemon", "build", fixture, "--out", output])
        check(command([output]).stdout == expected.encode(), f"incorrect {name} output on {target}")
    linker = os.environ.get("FAI_LINKER") if host.endswith("-msvc") else shutil.which(os.environ.get("CC", "cc"))
    check(linker and compiler.file_digest(Path(linker)) == a["linker"], "linker changed before edit replay")
    failures = []
    try:
        incremental = workspace.qualify(cli, folder / "workspace", linker, info)
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        failures.append(f"workspace: {error}")
        print(failures[-1], file=sys.stderr, flush=True)
    try:
        observations = compatibility.qualify(tools["fai"], cli, folder)
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        failures.append(f"clients: {error}")
    check(not failures, "\n".join(failures))
    check(source_revision(ROOT) == commit and compiler.source_id() == metadata["compiler"]["sourceId"]
          and compiler.file_digest(seed) == pin["sha256"] and rebuild.inventory(ROOT / "compiler/src") == files
          and all(compiler.file_digest(tools[name]) == digest for name, digest in selected.items())
          and selected["fai-clif-adapter"] == a["adapter"] == manifest["adapter"]
          and selected["bootstrap_client"] == manifest["client"],
          "tool or source changed during qualification")
    summary = {
        "schemaVersion": 1, "target": host, "commit": commit, "directory": folder.name,
        "inputs": files, "seed": pin, "first": compiler.file_digest(first), "second": a["executable"],
        "third": b["executable"], "snapshot": b["snapshot"]["sha256"], "objects": len(b["objects"]),
        "semantics": semantics(b), "manifest": manifest, "client": info,
        "packageProducts": package_results(folder / "compatibility", observations, b),
        "numericCallbacks": json.loads((folder / "compatibility/numeric-callbacks.json").read_bytes()),
        "catalog": rebuild.digest(json.loads((folder / "compatibility/catalog-inputs.json").read_bytes())),
        "archive": compiler.file_digest(folder / "candidate.zip"),
        "compatibility": observations, "host": metadata["compiler"], "linker": a["linker"],
        "workspace": incremental,
        "reports": {label: compiler.file_digest(folder / label / "generation.json")
                    for label in ("two", "three")},
    }
    rebuild.write(folder / "native.json", summary)
    bootstrap.write_json(OUT / "reports" / f"native-{host}.json", summary)
    print(f"Native qualification passed for {host}: {cli}")


def matrix():
    config = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())
    jobs = list(targets().values())
    print("rust=" + config["toolchain"]["channel"])
    print("matrix=" + json.dumps({"include": jobs}, separators=(",", ":")))


def verify_reports(folder, commit):
    """Require exactly the scheduled native reports from the same source revision."""
    names = targets()
    paths = {path.name: path for path in folder.glob("*.json")}
    expected_paths = {f"native-{host}.json" for host in names}
    check(set(paths) == expected_paths,
          f"native reports are incomplete or unexpected: missing {sorted(expected_paths - paths.keys())}, "
          f"unexpected {sorted(paths.keys() - expected_paths)}")
    seed = tomllib.loads((ROOT / "bootstrap/seed.toml").read_text())
    expected = rebuild.inventory(ROOT / "compiler/src")
    sources = compiler.source_id()
    catalog = rebuild.digest(compatibility.catalog_inputs())
    print("## Native compiler qualification\n")
    print(f"Source `{commit}` · Rust seed `{seed['revision']}`\n")
    print("| Native host | Objects | Client comparisons | Identical executable SHA-256 | Archive SHA-256 |")
    print("|---|---:|---:|---|---|")
    shared = None
    for host in names:
        row = json.loads(paths[f"native-{host}.json"].read_bytes())
        check(row["schemaVersion"] == 1 and row["commit"] == commit and row["target"] == host
              and row["inputs"] == expected and row["catalog"] == catalog
              and row["seed"]["pin"] == {**seed, "target": host}
              and row["seed"]["buildInfo"]["sourceId"] == seed["source-id"]
              and row["seed"]["buildInfo"]["target"] == host and row["host"]["sourceId"] == sources
              and row["host"]["target"] == row["client"]["target"] == row["manifest"]["target"] == host,
              f"{host}: inconsistent native qualification inputs")
        check(all(tool["schemaVersion"] == 1 and tool["profile"] == "ci"
                  and tool["debugAssertions"] is True
                  for tool in (row["host"], row["client"], row["seed"]["buildInfo"])),
              f"{host}: unverified build settings")
        check(row["manifest"]["schemaVersion"] == 1 and row["objects"] > len(expected)
              and row["second"] == row["third"] == row["manifest"]["compiler"]
              and row["manifest"]["hostToolBuildId"] == row["host"]["toolBuildId"]
              and row["client"]["toolBuildId"] == row["client"]["backendBuildId"] == hashlib.sha256(
                  rebuild.canonical(row["manifest"]) + b"\n").hexdigest()
              and row["client"]["sourceId"] == row["manifest"]["sources"] == rebuild.digest([sources, expected]),
              f"{host}: native generation or installed identity differs")
        observed = row["semantics"]
        check(observed.keys() == SEMANTIC_DIGESTS | {"definitions", "blocks"}
              and observed["definitions"] + 1 == row["objects"] and observed["blocks"] >= observed["definitions"],
              f"{host}: incomplete semantic inventory")
        if shared is None:
            shared = observed
        else:
            for field in sorted(shared):
                check(shared[field] == observed[field], f"{host}: different compiler semantics: {field}")
        check(compatibility.required() == set(row["compatibility"]), f"{host}: incomplete client comparisons")
        check(row.get("numericCallbacks") == compatibility.numeric_expected(),
              f"{host}: incorrect higher-order integer results")
        work = row["workspace"]
        check(work["check"]["cold"] > work["check"]["warm"] == work["retained"]["recomputed"] == 0
              and work["initial"]["index"] == work["retained"]["index"]
              and work["initial"]["transferred"] == len(workspace.standard_keys()) + 2
              and work["retained"]["transferred"] == 0 and work["moved"]["transferred"] == 1
              and work["type"]["transferred"] == 2 and work["changed"] == ["Provider.add"]
              and work["objects"] == work["warm"] == work["disk"] > 1,
              f"{host}: incremental evidence differs")
        for digest in (row["first"], row["second"], row["archive"], row["snapshot"], row["linker"],
                       row["seed"]["sha256"], row["manifest"]["adapter"], row["manifest"]["sdk"],
                       row["manifest"]["client"], row["host"]["toolBuildId"],
                       row["packageProducts"]["rust"], row["packageProducts"]["fai"],
                       *(observed[key] for key in SEMANTIC_DIGESTS),
                       row["reports"]["two"], row["reports"]["three"], work["executable"],
                       work["initial"]["index"], *row["compatibility"].values()):
            check(isinstance(digest, str) and len(digest) == 64 and all(c in "0123456789abcdef" for c in digest),
                  f"{host}: missing evidence digest")
        print(f"| `{host}` | {row['objects']:,} | {len(row['compatibility'])} | `{row['third']}` | `{row['archive']}` |")
    print(f"\nAll hosts agree on signatures, local binder types, {shared['definitions']:,} reachable "
          f"definitions, layouts and {shared['blocks']:,} ownership blocks.")
    print(f"\nSemantic inventory SHA-256: `{rebuild.digest(shared)}`")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--target", choices=release_targets(), default=compiler.host()[0])
    modes.add_argument("--matrix", action="store_true", help="emit native workflow settings")
    modes.add_argument("--verify-reports", type=Path, help="check all native reports against this checkout")
    parser.add_argument("--no-build", action="store_true", help="require a cached seed")
    options = parser.parse_args()
    try:
        if options.matrix:
            matrix()
        elif options.verify_reports:
            verify_reports(options.verify_reports, rebuild.history(ROOT))
        else:
            run(options.target, options.no_build)
    except (ValueError, OSError, KeyError, bootstrap.BootstrapError, subprocess.SubprocessError,
            release.ReleaseError, compiler.BundleError) as error:
        print(f"native qualification: {error}", file=sys.stderr)
        sys.exit(1)
