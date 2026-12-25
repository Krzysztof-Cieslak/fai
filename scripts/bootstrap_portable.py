"""Build, compare and relocate self-hosted Fai compiler generations."""

from functools import cache
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import time
import zipfile

from bootstrap_native import check, tool_identity
import bootstrap_rebuild as rebuild
import compiler
import release


ROOT = compiler.ROOT
OUT = ROOT / "target/bootstrap"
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


def compiler_one(seed, sources, folder):
    executable = folder / ("compiler-1" + SUFFIX)
    env = {**os.environ, "FAI_CACHE_DIR": str(folder / "seed-cache")}
    command([seed, "--no-daemon", "--no-local", "--frozen", "-C", sources,
             "build", "--bin", "fai-boot", "--out", executable], env=env)
    return rebuild.regular(executable)


def build_args(producer, tools, sdk, metadata, target, folder, files, *, mode="default"):
    _, identity = tool_identity(producer, tools["fai-clif-adapter"], sdk)
    linker = (os.environ.get("FAI_LINKER") if target.endswith("-msvc") else
              shutil.which(os.environ.get("CC", "cc")))
    check(linker and Path(linker).is_file(), "missing host linker")
    args = [producer, "program", "--target", target, "build", mode, tools["fai-clif-adapter"],
            identity, folder / "cache", folder / "work", linker, sdk, *metadata["nativeFlags"],
            "--", *files]
    return args, identity, Path(linker)


def build_host(root, name, producer, tools, sdk, metadata, target, folder):
    """Build a Fai host program with the complete current standard library."""
    import host_tools
    host_tools.stage(root, name, folder, issuer=metadata.get("compiler", {}).get("toolBuildId"))
    sources = rebuild.inventory(folder / "src")
    # Relative paths keep the entire command within the Windows argument budget.
    files = [name.removeprefix("/") for name in rebuild.source_args(sources)]
    args, identity, _ = build_args(producer, tools, sdk, metadata, target, folder, files, mode="complete-library")
    result = command(args, cwd=folder)
    row = json.loads(result.stdout)
    check(row.get("ok") and not row["diagnostics"] and not result.stderr,
          f"{name} build failed: {str(row.get('diagnostics'))[:1500]} {result.stderr[:500]!r}")
    objects = compare_inputs(row, target, folder, identity)
    output = rebuild.regular(Path(row["program"]))
    check(output == folder / "work" / "0" / ("program" + SUFFIX)
          and rebuild.inventory(folder / "src") == sources, f"{name} inputs or output changed during the build")
    print(f"{name}: {len(objects)} objects, {compiler.file_digest(output)}", flush=True)
    return output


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


def recovery(cli, reference):
    info = json.loads(command([cli, "build-info"]).stdout)
    producer = json.loads(command([reference, "build-info"]).stdout)
    check(info["toolBuildId"] != producer["toolBuildId"] and info["target"] == producer["target"],
          "candidate and reference daemon identities are not isolated")
    source = cli.parent.parent / "sdk/std/core/Prelude.fai"
    original = source.read_bytes()
    try:
        source.write_bytes(original + b"// drift\n")
        invalid = command([cli, "build-info"], status=3)
        check(b"checksum mismatch" in invalid.stderr, "candidate accepted an altered SDK")
        check(json.loads(command([reference, "build-info"]).stdout) == producer,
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
