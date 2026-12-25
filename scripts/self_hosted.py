"""Build the Fai compiler with a pinned Fai release and the current native SDK."""

from contextlib import contextmanager, nullcontext, redirect_stdout
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.request
import zipfile

import compiler
import native_archive


# SHA-256 of the immutable release.json asset, checked in for offline builds.
PRODUCER_VERSION = "0.3.0-alpha"
PRODUCER = "0cccf59714dc5ca2726de2d79b7e5a8f1c1adc7fb509cbedfba58d395ae13af4"
RELEASE = f"https://github.com/Krzysztof-Cieslak/fai/releases/download/v{PRODUCER_VERSION}/"
RELEASE_FILES = ("metadata.json", "LICENSE")
NATIVE_PACKAGES = frozenset({
    "fai-span", "fai-diagnostics", "fai-db", "fai-package", "fai-package-store",
    "fai-toolchain", "fai-cli", "fai-driver", "fai-server", "fai-lsp",
    "fai-clif-adapter", "fai-runtime", "fai-corpus", "fai-bench-workloads", "fai-bench",
})
NATIVE_FEATURES = {
    "fai-driver": {"allocation-stats"},
    "fai-runtime": {"allocation-stats", "fuzzing", "native-libraries"},
}


def require(condition, message):
    if not condition:
        raise compiler.BundleError(message)


def pinned(root, target):
    data = (root / "bootstrap/producer.json").read_bytes()
    require(hashlib.sha256(data).hexdigest() == PRODUCER, "unexpected bootstrap release manifest")
    release = json.loads(data)
    require(release["version"] == PRODUCER_VERSION and release["tag"] == f"v{PRODUCER_VERSION}"
            and target in release["targets"], f"no verified Fai {PRODUCER_VERSION} compiler for {target}")
    return release["targets"][target]


def unpack_producer(archive, directory, entry):
    """Only a verified compiler archive can provide the first build's SDK and tools."""
    asset = entry["compiler"]
    info = entry["buildInfo"]
    require(archive.stat().st_size == asset["size"] and compiler.file_digest(archive) == asset["sha256"],
            f"Fai {PRODUCER_VERSION} archive checksum mismatch")
    with (zipfile.ZipFile(archive) if asset["name"].endswith(".zip") else tarfile.open(archive, "r:gz")) as source:
        unpack(source, directory, info["target"], metadata=RELEASE_FILES)


def verify_producer(binary, entry):
    """Authenticate the entire installation before invoking even its build-info command."""
    info = entry["buildInfo"]
    require(binary.is_file() and not binary.is_symlink(),
            f"missing Fai {PRODUCER_VERSION}; run python3 scripts/compiler.py fetch-producer or set FAI_BOOTSTRAP_COMPILER")
    require(compiler.file_digest(binary) == entry["compiler"]["executableSha256"],
            f"Fai {PRODUCER_VERSION} executable checksum mismatch")
    directory = binary.parent.parent
    require(binary == directory / "bin" / compiler.executable_name(info), "expected the bootstrap kit's bin/fai")
    # A launcher-managed installation also has an ownership receipt.
    paths = files(directory, info["target"], metadata=(*RELEASE_FILES, "receipt.json"))
    require(paths.keys() == verify_identity(directory, info).keys(), "unexpected files in bootstrap compiler kit")
    metadata = directory / "metadata.json"
    if metadata.exists():
        require(json.loads(metadata.read_bytes()) == info, "incorrect bootstrap archive metadata")


def producer(root, target, cache, *, fetch=False):
    entry = pinned(root, target)
    asset = entry["compiler"]
    info = entry["buildInfo"]
    # The same native client can run different Fai compilers. The installation
    # identity binds the client, Fai executable, adapter and SDK together.
    key = info["toolBuildId"]
    directory = cache / "producers" / key
    relative = Path("bin") / compiler.executable_name(info)

    def probe(binary):
        verify_producer(binary, entry)
        observed = json.loads(subprocess.check_output([binary, "build-info"], cwd=root, timeout=60))
        require(observed == info, f"Fai {PRODUCER_VERSION} compiler identity mismatch")
        return binary

    if "FAI_BOOTSTRAP_COMPILER" in os.environ:
        return probe(Path(os.environ["FAI_BOOTSTRAP_COMPILER"]).expanduser().absolute())
    if fetch:
        with compiler.bundle_lock(cache, key):
            if not directory.exists():
                print(f"Fetching the pinned Fai {PRODUCER_VERSION} compiler for {target}", file=sys.stderr)
                directory.parent.mkdir(parents=True, exist_ok=True)
                with tempfile.TemporaryDirectory(dir=directory.parent) as tmp:
                    archive = Path(tmp) / asset["name"]
                    with urllib.request.urlopen(RELEASE + asset["name"], timeout=180) as response:
                        with archive.open("xb") as output:
                            remaining = asset["size"] + 1
                            while remaining and (block := response.read(min(remaining, 1 << 20))):
                                remaining -= len(block)
                                output.write(block)
                    staged = Path(tmp) / "kit"
                    unpack_producer(archive, staged, entry)
                    probe(staged / relative)
                    staged.rename(directory)
                    return directory / relative
    return probe(directory / relative)


def check_graph(metadata):
    """Check local sources and feature declarations, including test-only dependencies."""
    root = Path(metadata["workspace_root"])
    members = set(metadata["workspace_members"])
    require(members and set(metadata["workspace_default_members"]) == members,
            "the complete native workspace must be selected by default")
    seen = set()
    for package in metadata["packages"]:
        name = package["name"]
        if package["source"] is not None:
            require(not name.startswith("fai-"), f"unexpected external Fai dependency: {name}")
            continue
        require(name in NATIVE_PACKAGES and name not in seen and package["id"] in members
                and Path(package["manifest_path"]) == root / "crates" / name / "Cargo.toml",
                f"unexpected native Cargo package: {name}")
        seen.add(name)
        require(package["features"].keys() == NATIVE_FEATURES.get(name, set()),
                f"unexpected native feature set for {name}: {sorted(package['features'])}")
        # Cargo retains declarations for other platforms even in a host-filtered graph.
        for dep in package["dependencies"]:
            if "path" in dep:
                require(dep["name"] in NATIVE_PACKAGES and Path(dep["path"]) == root / "crates" / dep["name"],
                        f"unexpected path dependency of {name}: {dep['name']}")
    require(seen == NATIVE_PACKAGES and len(members) == len(seen),
            f"incomplete native Cargo graph: {sorted(NATIVE_PACKAGES - seen)}")
    return sorted(seen)


def native_graph(root, env):
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--all-features",
         "--filter-platform", compiler.host()[0]], cwd=root, env=env)
    return check_graph(json.loads(metadata))


def native_tools(root, env, profile, target, *, release=False, build=True):
    """Build the JIT adapter and the separately linked runtime archive."""
    suffix = ".exe" if "windows" in target else ""
    base = Path(env.get("CARGO_TARGET_DIR", root / "target"))
    if not base.is_absolute():
        base = root / base
    args = ["cargo", "build", "--locked", "--profile", profile,
            "-p", "fai-clif-adapter", "--bin", "fai-clif-adapter"]
    runtime_dir = base / f"runtime-{profile}"
    if release:
        args.extend(["--target", target])
    if release or "CARGO_BUILD_TARGET" in env:
        base /= target
    base /= profile
    if build:
        subprocess.run(args, cwd=root, env=env, stdout=sys.stderr, check=True)
        native_archive.build(root, env, profile, target, runtime_dir, base / "runtime.zip")
    return {"runtime": base / "runtime.zip",
            "fai-clif-adapter": base / ("fai-clif-adapter" + suffix)}


def cached_tools(root, env, expected, cache):
    """Retain the adapter and the raw linker inputs independently of the Fai programs."""
    import bootstrap_portable as portable

    profile, target = expected["profile"], expected["target"]
    key = compiler.native_key(expected, root)
    directory = cache / "native" / key
    paths = native_tools(root, env, profile, target, build=False)
    tools = {name: directory / path.name for name, path in paths.items()}
    with compiler.bundle_lock(cache, key):
        if not directory.exists():
            native_graph(root, env)
            built = native_tools(root, env, profile, target)
            directory.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(dir=directory.parent) as tmp:
                staging = Path(tmp) / "tools"
                frozen = portable.freeze_tools(staging, built)
                require(compiler.native_key(expected, root) == key, "native inputs changed during the build")
                data = {"key": key, "files": {p.name: compiler.file_digest(p) for p in frozen.values()}}
                (staging / "manifest.json").write_text(json.dumps(data, sort_keys=True) + "\n")
                staging.rename(directory)
        else:
            print(f"Reusing native tools {key[:12]} ({profile})", file=sys.stderr)
        manifest = directory / "manifest.json"
        require(not directory.is_symlink() and directory.is_dir()
                and set(directory.iterdir()) == {manifest, *tools.values()}
                and all(p.is_file() and not p.is_symlink() for p in (manifest, *tools.values())),
                "invalid native tool cache inventory")
        require(json.loads(manifest.read_bytes()) == {
            "key": key, "files": {p.name: compiler.file_digest(p) for p in tools.values()}
        } and os.access(tools["fai-clif-adapter"], os.X_OK), "invalid native tool cache checksums or mode")
    return tools


def sources(root):
    """Hash the exact files fed to the self-compiler, independently of its host."""
    from bootstrap_rebuild import digest, inventory
    inputs = inventory(root / "compiler/src")
    require("Main.fai" in inputs and all(k.endswith(".fai") for k in inputs), "invalid compiler source tree")
    return digest([compiler.source_id(root), inputs])


@contextmanager
def link_environment(target, env):
    # Git Bash can put an unrelated link.exe first. Keep the native linker
    # selection identical in the Rust runtime build and both Fai generations.
    keys = ("PATH", "FAI_LINKER", "FAI_TOOLCHAIN", "FAI_TOOLCHAIN_DISPATCHED", "FAI_TOOLCHAIN_PROBE")
    saved = {k: os.environ.get(k) for k in keys}
    try:
        for key in keys[2:]:
            os.environ.pop(key, None)
        if target.endswith("-msvc"):
            import release
            native = release.release_environment(target, environ=env)
            os.environ["PATH"] = native["PATH"]
            os.environ["FAI_LINKER"] = native[f"CARGO_TARGET_{target.upper().replace('-', '_')}_LINKER"]
        yield
    finally:
        for key, value in saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def write_json(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent,
                                     delete=False) as out:
        json.dump(data, out, sort_keys=True, indent=2)
        out.write("\n")
    os.replace(out.name, path)


def sdk_contents(directory):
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
    files = sdk_contents(directory)
    require(files == data["files"], "SDK file checksums differ")
    archive = "fai_runtime.lib" if target.endswith("-windows-msvc") else "libfai_runtime.a"
    require(data.get("archive", archive) == archive, "SDK runtime archive differs from host")
    for name in ["runtime-abi.json", "std/core/Prelude.fai", "lib/" + archive,
                 *("lib/" + lib for lib in build["nativeLibraries"])]:
        require(name in files, f"SDK missing {name}")
    return data


def validate_layout(layout):
    header = layout["header"]
    require(layout["wordBytes"] == 8 and layout["unit"] == 1 and layout["compact"]["fields"] == 8
            and (header["rc"], header["descriptor"], header["size"]) == (0, 8, 16)
            and header["immortal"] == 1 << 38 and header.get("shared") == 1 << 39
            and header.get("stateMask") == (1 << 40) - 1
            and layout["string"]["length"] == 24 and layout["string"]["bytes"] == 32
            and layout["closure"] == {"arity": 32, "captures": 40, "code": 24, "env": 48},
            "incompatible runtime object or closure layout")
    require(layout["array"] == {"length": 24, "elements": 32}
            and layout["int"] == layout["float"] == 24
            and layout["compact"] == {"fields": 8, "bit": 1 << 63, "countShift": 59,
                                      "scalarShift": 51, "tagShift": 40},
            "incompatible array or scalar field layout")


def export_sdk(root, work, tools, target, profile, producer, *, counters=False):
    """Link a Fai probe with the actual archive, then verify its export independently."""
    import bootstrap_portable as portable

    exported = work / "export"
    with tempfile.TemporaryDirectory(dir=work) as directory:
        stage = Path(directory)
        raw = stage / compiler.file_digest(tools["runtime"])
        native = native_archive.extract(tools["runtime"], raw, target, profile)
        shutil.copytree(root / "std", raw / "std")
        search = "/LIBPATH:" if target.endswith("-msvc") else "-L"
        flags = [search + str(raw / name) for name in native["directories"]]
        probe = portable.build_host(root, "sdk", producer, tools, raw,
                                    {"nativeFlags": flags + native["nativeFlags"]}, target, stage / "probe")
        request = stage / "request.json"
        sources = [path.relative_to(root).as_posix() for path in compiler.source_files(root)]
        write_json(request, {**native, "sources": sources})
        metadata = json.loads(subprocess.check_output([probe, request, root, raw, exported], cwd=root, timeout=120))
    host = metadata["compiler"]
    require(host["sourceId"] == compiler.source_id(root) and host["target"] == target
            and host["profile"] == profile and host["debugAssertions"] is (profile != "release")
            and metadata["allocationCounters"] is (profile != "release" or counters)
            and metadata["nativeFlags"] == native["nativeFlags"] and metadata["files"] == sdk_contents(exported)
            and host["version"] == tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"],
            "SDK source identity, runtime profile, files or link flags differ")
    write_json(exported / "manifest.json", metadata)
    sdk = work / compiler.file_digest(exported / "manifest.json")
    if not sdk.exists():
        exported.rename(sdk)
    else:
        shutil.rmtree(exported)
    if not counters:
        validate_sdk(sdk, sdk.name, target, profile)
    validate_layout(json.loads((sdk / "runtime-abi.json").read_bytes()))
    return sdk, metadata


def build_kit(root, destination, tools, seed, target, env, *, reproduce=False, evidence=None):
    """Produce a fresh, relocatable installation; verify a second self-build for releases."""
    import bootstrap_portable as portable
    import bootstrap_rebuild as rebuild

    profile = env["FAI_BUILD_PROFILE"]
    expected = sources(root)
    entry = pinned(root, target)
    # Each source path is an argument. A deep cache key repeated for every
    # module can exceed the Windows command-line limit.
    staging = nullcontext(evidence) if evidence else tempfile.TemporaryDirectory(prefix="fai-build-")
    with staging as tmp, link_environment(target, env), redirect_stdout(sys.stderr):
        work = Path(tmp).resolve()
        tools = portable.freeze_tools(work / "host-tools", tools)
        project = work / "compiler"
        shutil.copytree(root / "compiler/src", project / "src")
        for path in ("fai.toml", "fai.lock", "bench/QueryWork.fai"):
            (project / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(root / "compiler" / path, project / path)
        inputs = rebuild.inventory(project / "src")
        require(rebuild.digest([compiler.source_id(root), inputs]) == expected,
                "compiler inputs changed before bootstrap")
        verify_producer(seed, entry)
        first = portable.compiler_one(seed, project, work)
        verify_producer(seed, entry)
        sdk, metadata = export_sdk(root, work, tools, target, profile, first)
        second, output = portable.generation(first, tools, sdk, metadata, target, work, project / "src", "two")
        proof = {"producer": entry["buildInfo"]["toolBuildId"], "first": compiler.file_digest(first),
                 "second": output["executable"], "objects": len(output["objects"]),
                 "objectDigest": rebuild.digest(output["objects"]), "snapshot": output["snapshot"]["sha256"],
                 "semantics": portable.semantics(output)}
        require(proof["first"] == output["producer"], "wrong first compiler")
        if reproduce:
            _, repeated = portable.generation(second, tools, sdk, metadata, target, work, project / "src", "three")
            portable.identical(output, repeated)
            proof["third"] = repeated["executable"]
        public = portable.build_host(root, "client", second, tools, sdk, metadata, target, work / "client")
        tools = {**tools, "bootstrap_client": public}
        client, installed = portable.stage(second, destination, sdk, metadata, tools, inputs)
        info = json.loads(subprocess.check_output([client, "build-info"], cwd=root, timeout=60))
        require(installed["compiler"] == proof["second"] and installed["adapter"] == output["adapter"]
                and installed["sdk"] == sdk.name and info["sourceId"] == expected == sources(root)
                and rebuild.inventory(project / "src") == inputs,
                "compiler or native inputs changed while building")
        verify_identity(destination, info)
        return info, proof


def file_allowed(name, windows):
    """Only the fixed program names, SDK libraries and standard sources can travel."""
    if re.search(r"(?i)(?:^|/)(?:con|prn|aux|nul|com\d|lpt\d)(?:\.|/|$)", name):
        return False
    suffix = ".exe" if windows else ""
    if name in {"bin/fai" + suffix, "libexec/fai-compiler" + suffix, "libexec/fai-clif-adapter" + suffix,
                "candidate.json", "sdk/manifest.json", "sdk/runtime-abi.json"}:
        return True
    if re.fullmatch(r"sdk/std/(?:[A-Za-z0-9_-]+/)*[A-Z][A-Za-z0-9_]*\.fai", name):
        return True
    return re.fullmatch(r"sdk/lib/[A-Za-z0-9_-][A-Za-z0-9._-]*\.(?:lib|a)", name) is not None


def verify_build(info, proof, *, pinned, reproduce=False):
    """Require complete build observations and the same producer, program and target."""
    def digest(value):
        return isinstance(value, str) and re.fullmatch("[a-f0-9]{64}", value) is not None

    components = info.get("selfHosted", {})
    semantics = proof.get("semantics", {})
    require(proof.get("producer") == pinned["buildInfo"]["toolBuildId"]
            and pinned["buildInfo"]["target"] == info["target"]
            and all(digest(proof.get(key)) for key in ("first", "second", "objectDigest", "snapshot"))
            and all(digest(components.get(key)) for key in ("compilerSha256", "adapterSha256", "sdkSha256"))
            and proof["second"] == components["compilerSha256"]
            and (not reproduce or proof["second"] == proof.get("third"))
            and info["backendBuildId"] == info["toolBuildId"]
            and type(proof.get("objects")) is int and proof["objects"] > 1
            and type(semantics.get("definitions")) is int and type(semantics.get("blocks")) is int
            and semantics["definitions"] + 1 == proof["objects"]
            and semantics["blocks"] >= semantics["definitions"]
            and all(digest(semantics.get(key)) for key in
                    ("signatures", "locals", "reachable", "typed", "owned", "representations")),
            "incomplete or inconsistent compiler self-build")


def verify_identity(directory, info):
    """Verify host and program identities without starting any cached program."""
    def manifest(name, expected):
        path = directory / name
        require(path.is_file() and not path.is_symlink() and path.stat().st_size <= 1 << 20,
                f"missing or invalid compiler manifest: {name}")
        data = path.read_bytes()
        require(hashlib.sha256(data).hexdigest() == expected, f"compiler checksum mismatch: {name}")
        return json.loads(data)

    kit = manifest("candidate.json", info["toolBuildId"])
    sdk = manifest("sdk/manifest.json", kit["sdk"])
    suffix = ".exe" if "windows" in info["target"] else ""
    required = {
        "bin/fai" + suffix: kit["client"],
        "libexec/fai-compiler" + suffix: kit["compiler"],
        "libexec/fai-clif-adapter" + suffix: kit["adapter"],
    }
    require(kit["schemaVersion"] == sdk["schemaVersion"] == sdk["runtimeAbiVersion"] == 1
            and kit["sources"] == info["sourceId"] and kit["target"] == info["target"]
            and sdk["compiler"]["toolBuildId"] == kit["hostToolBuildId"]
            and sdk["allocationCounters"] is info["debugAssertions"]
            and all(sdk["compiler"][k] == info[k] for k in ("target", "version", "profile", "debugAssertions", "nativeLibraries"))
            and info["backendBuildId"] == info["toolBuildId"]
            and info["selfHosted"] == {"compilerSha256": kit["compiler"], "adapterSha256": kit["adapter"],
                                       "sdkSha256": kit["sdk"]}, "incompatible self-hosted compiler metadata")
    require("manifest.json" not in sdk["files"], "SDK inventory cannot replace its own checksum")
    required.update({"sdk/" + name: digest for name, digest in sdk["files"].items()})
    archive = "fai_runtime.lib" if suffix else "libfai_runtime.a"
    require(sdk["archive"] == archive and {"sdk/lib/" + archive, "sdk/std/core/Prelude.fai", "sdk/runtime-abi.json",
                                         *("sdk/lib/" + lib for lib in info["nativeLibraries"])} <= required.keys(),
            "incomplete compiler SDK")
    for name, expected in required.items():
        path = directory / name
        require(file_allowed(name, bool(suffix)) and path.is_file() and not path.is_symlink()
                and (suffix or not name.startswith(("bin/", "libexec/")) or os.access(path, os.X_OK))
                and compiler.file_digest(path) == expected, f"compiler checksum mismatch: {name}")
    return {**required, "candidate.json": info["toolBuildId"], "sdk/manifest.json": kit["sdk"]}


def files(directory, target, *, metadata=("manifest.json",)):
    require(directory.is_dir() and not directory.is_symlink(), "invalid compiler directory")
    items = {}
    for path in directory.rglob("*"):
        require(not path.is_symlink(), f"symlink in compiler installation: {path}")
        if path.is_dir():
            continue
        name = path.relative_to(directory).as_posix()
        if name in metadata:
            require(path.is_file(), f"invalid compiler metadata: {name}")
            continue
        require(path.is_file() and file_allowed(name, "windows" in target), f"unexpected compiler file: {name}")
        items[name] = path
    return items


def unpack(archive, directory, target, *, metadata=("manifest.json",)):
    """Use the same regular-file and size limits for cached bundles and published kits."""
    zipped = isinstance(archive, zipfile.ZipFile)
    seen = set()
    remaining = 2**31 - 1
    for item in archive.infolist() if zipped else archive:
        if zipped:
            name, size = item.filename, item.file_size
            regular = stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG)
        else:
            name, size = item.name, item.size
            regular = item.isfile()
        require(regular and (name in metadata or file_allowed(name, "windows" in target)),
                "unsafe compiler archive members")
        require(len(seen) < 1024 and name not in seen and 0 <= size <= remaining,
                "invalid compiler bundle size or duplicate file")
        seen.add(name)
        remaining -= size
        path = directory / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with (archive.open(item) if zipped else archive.extractfile(item)) as source, path.open("xb") as dest:
            shutil.copyfileobj(source, dest)
            require(dest.tell() == size, "compiler archive member size mismatch")
        if name.startswith(("bin/", "libexec/")):
            path.chmod(0o755)
    require(seen.issuperset(metadata), "missing compiler archive metadata")
