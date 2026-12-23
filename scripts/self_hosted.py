"""Build the Fai compiler with the last published Rust binary and the current native SDK."""

from contextlib import contextmanager, nullcontext, redirect_stdout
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


# SHA-256 of the immutable release.json asset for v0.2.0. The file is also
# checked in so an offline build needs only its host's verified executable.
PRODUCER = "e4b43055edd3f0f453e224e5f5fa46a2bb94afad105f167ecdf0693e820760a0"
RELEASE = "https://github.com/Krzysztof-Cieslak/fai/releases/download/v0.2.0/"
REFERENCE = frozenset({
    "fai-syntax", "fai-fmt", "fai-resolve", "fai-types", "fai-core", "fai-rc",
    "fai-codegen", "fai-contracts", "fai-tests", "fai-test-cases",
})


def require(condition, message):
    if not condition:
        raise compiler.BundleError(message)


def pinned(root, target):
    path = root / "bootstrap/producer.json"
    require(compiler.file_digest(path) == PRODUCER, "unexpected bootstrap release manifest")
    release = json.loads(path.read_bytes())
    require(release["version"] == "0.2.0" and release["tag"] == "v0.2.0"
            and target in release["targets"], f"no verified Fai 0.2.0 compiler for {target}")
    return release["targets"][target]


def producer_binary(archive, dest, asset):
    """Read only the pinned executable, without extracting archive paths."""
    require(archive.stat().st_size == asset["size"] and compiler.file_digest(archive) == asset["sha256"],
            "Fai 0.2.0 archive checksum mismatch")
    with dest.open("xb") as output:
        if asset["name"].endswith(".zip"):
            with zipfile.ZipFile(archive) as zipped, zipped.open("bin/fai.exe") as src:
                shutil.copyfileobj(src, output)
        else:
            with tarfile.open(archive, "r:gz") as tar:
                entry = tar.getmember("bin/fai")
                require(entry.isfile(), "invalid Fai 0.2.0 executable")
                with tar.extractfile(entry) as src:
                    shutil.copyfileobj(src, output)
    require(compiler.file_digest(dest) == asset["executableSha256"], "incorrect Fai 0.2.0 executable")
    dest.chmod(0o755)


def producer(root, target, cache, *, fetch=False):
    entry = pinned(root, target)
    asset = entry["compiler"]
    key = asset["executableSha256"]
    binary = cache / "producers" / key / ("fai.exe" if "windows" in target else "fai")
    if "FAI_BOOTSTRAP_COMPILER" in os.environ:
        binary = Path(os.environ["FAI_BOOTSTRAP_COMPILER"]).expanduser().absolute()
    elif fetch:
        with compiler.bundle_lock(cache, key):
            if not binary.exists():
                print(f"Fetching the pinned Fai 0.2.0 compiler for {target}", file=sys.stderr)
                binary.parent.mkdir(parents=True, exist_ok=True)
                with tempfile.TemporaryDirectory(dir=binary.parent) as tmp:
                    archive = Path(tmp) / asset["name"]
                    with urllib.request.urlopen(RELEASE + asset["name"], timeout=180) as response:
                        with archive.open("xb") as output:
                            remaining = asset["size"] + 1
                            while remaining and (block := response.read(min(remaining, 1 << 20))):
                                remaining -= len(block)
                                output.write(block)
                    dest = Path(tmp) / binary.name
                    producer_binary(archive, dest, asset)
                    dest.replace(binary)
    require(binary.is_file() and not binary.is_symlink(),
            "missing Fai 0.2.0; run python3 scripts/compiler.py fetch-producer or set FAI_BOOTSTRAP_COMPILER")
    require(compiler.file_digest(binary) == key, "Fai 0.2.0 executable checksum mismatch")
    observed = json.loads(subprocess.check_output([binary, "build-info"], cwd=root, timeout=60))
    require(observed == entry["buildInfo"], "Fai 0.2.0 compiler identity mismatch")
    return binary


def check_graph(tree):
    """Reject Rust language phases, including features activated only by tests."""
    packages = set()
    for line in tree.splitlines():
        if not line.startswith("fai-"):
            continue
        package, _, features = line.partition("|")
        name = package.split()[0]
        require(name not in REFERENCE and "rust-reference" not in features.split(","),
                f"Rust reference compiler reached the native build: {line}")
        packages.add(name)
    require({"fai-cli", "fai-driver", "fai-clif-adapter", "fai-runtime"} <= packages,
            "incomplete native Cargo graph")
    return sorted(packages)


def native_graph(root, env):
    tree = subprocess.check_output(
        ["cargo", "tree", "--locked", "--no-dedupe", "--prefix", "none",
         "--edges", "normal,build,dev", "--format", "{p}|{f}"],
        cwd=root, env=env, text=True)
    return check_graph(tree)


def native_tools(root, env, profile, target, *, release=False, build=True):
    """Compile the host, adapter and SDK exporter with one feature selection."""
    suffix = ".exe" if "windows" in target else ""
    base = Path(env.get("CARGO_TARGET_DIR", root / "target"))
    if not base.is_absolute():
        base = root / base
    args = ["cargo", "build", "--locked", "--profile", profile, "-p", "fai-cli", "--bin", "fai",
            "-p", "fai-clif-adapter", "--bin", "fai-clif-adapter",
            "-p", "fai-driver", "--example", "bootstrap_sdk"]
    if release:
        args.extend(["--target", target, "-p", "fai-installer", "--bin", "fai-installer"])
    if release or "CARGO_BUILD_TARGET" in env:
        base /= target
    if build:
        subprocess.run(args, cwd=root, env=env, stdout=sys.stderr, check=True)
    base /= profile
    return {"bootstrap_client": base / ("fai" + suffix),
            "bootstrap_sdk": base / "examples" / ("bootstrap_sdk" + suffix),
            "fai-clif-adapter": base / ("fai-clif-adapter" + suffix)}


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


def export_sdk(root, work, tools, target, profile):
    """Prepare the runtime, native linker inputs and authenticated standard modules."""
    import bootstrap
    import bootstrap_data
    exported = work / "export"
    metadata = json.loads(subprocess.check_output([tools["bootstrap_sdk"], exported], cwd=root))
    host = metadata["compiler"]
    require(host["sourceId"] == compiler.source_id(root) and host["target"] == target
            and host["profile"] == profile and host["debugAssertions"] is (profile != "release")
            and host["version"] == tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"],
            "stale native host or SDK")
    metadata["files"] = bootstrap.contents(exported)
    bootstrap.write_json(exported / "manifest.json", metadata)
    sdk = work / compiler.file_digest(exported / "manifest.json")
    if not sdk.exists():
        exported.rename(sdk)
    else:
        shutil.rmtree(exported)
    bootstrap.validate_sdk(sdk, sdk.name, target, profile)
    bootstrap_data.validate_layout(json.loads((sdk / "runtime-abi.json").read_bytes()))
    return sdk, metadata


def build_kit(root, destination, tools, seed, target, env, *, reproduce=False, evidence=None):
    """Produce a fresh, relocatable installation; verify a second self-build for releases."""
    import bootstrap_portable as portable
    import bootstrap_rebuild as rebuild

    profile = env["FAI_BUILD_PROFILE"]
    expected = sources(root)
    pinned_hash = pinned(root, target)["compiler"]["executableSha256"]
    require(compiler.file_digest(seed) == pinned_hash, "bootstrap compiler changed before use")
    # Each source path is an argument. A deep cache key repeated for every
    # module can exceed the Windows command-line limit.
    staging = nullcontext(evidence) if evidence else tempfile.TemporaryDirectory(prefix="fai-build-")
    with staging as tmp, link_environment(target, env), redirect_stdout(sys.stderr):
        work = Path(tmp).resolve()
        tools = portable.freeze_tools(work / "host-tools", tools)
        sdk, metadata = export_sdk(root, work, tools, target, profile)
        project = work / "compiler"
        shutil.copytree(root / "compiler/src", project / "src")
        for path in ("fai.toml", "fai.lock", "bench/QueryWork.fai"):
            (project / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(root / "compiler" / path, project / path)
        inputs = rebuild.inventory(project / "src")
        require(rebuild.digest([metadata["compiler"]["sourceId"], inputs]) == expected,
                "compiler inputs changed before bootstrap")
        first = portable.compiler_one(seed, project, work)
        second, output = portable.generation(first, tools, sdk, metadata, target, work, project / "src", "two")
        proof = {"producer": pinned_hash, "first": compiler.file_digest(first),
                 "second": output["executable"], "objects": len(output["objects"]),
                 "objectDigest": rebuild.digest(output["objects"]), "snapshot": output["snapshot"]["sha256"],
                 "semantics": portable.semantics(output)}
        require(proof["first"] == output["producer"], "wrong first compiler")
        if reproduce:
            _, repeated = portable.generation(second, tools, sdk, metadata, target, work, project / "src", "three")
            portable.identical(output, repeated)
            proof["third"] = repeated["executable"]
        client, installed = portable.stage(second, destination, sdk, metadata, tools, inputs)
        info = json.loads(subprocess.check_output([client, "build-info"], cwd=root, timeout=60))
        require(installed["compiler"] == proof["second"] and installed["adapter"] == output["adapter"]
                and installed["sdk"] == sdk.name and info["sourceId"] == expected == sources(root)
                and compiler.file_digest(seed) == pinned_hash and rebuild.inventory(project / "src") == inputs,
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
    require(proof.get("producer") == pinned["compiler"]["executableSha256"]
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
    manifest = directory / "candidate.json"
    kit = json.loads(manifest.read_bytes())
    suffix = ".exe" if "windows" in info["target"] else ""
    required = {
        "bin/fai" + suffix: kit["client"],
        "libexec/fai-compiler" + suffix: kit["compiler"],
        "libexec/fai-clif-adapter" + suffix: kit["adapter"],
        "sdk/manifest.json": kit["sdk"],
        "candidate.json": info["toolBuildId"],
    }
    sdk = json.loads((directory / "sdk/manifest.json").read_bytes())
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
    return required


def files(directory, target):
    require(directory.is_dir() and not directory.is_symlink(), "invalid compiler directory")
    items = {}
    for path in directory.rglob("*"):
        require(not path.is_symlink(), f"symlink in compiler installation: {path}")
        if path.is_dir():
            continue
        name = path.relative_to(directory).as_posix()
        if name == "manifest.json":
            continue
        require(path.is_file() and file_allowed(name, "windows" in target), f"unexpected compiler file: {name}")
        items[name] = path
    return items


def unpack(zipped, directory, target):
    entries = zipped.infolist()
    names = {item.filename for item in entries}
    require(len(names) == len(entries) <= 1024 and "manifest.json" in names
            and sum(item.file_size for item in entries) < 2**31, "invalid compiler bundle size or duplicate file")
    for item in entries:
        name = item.filename
        require((name == "manifest.json" or file_allowed(name, "windows" in target))
                and stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG), "unsafe compiler archive members")
        path = directory / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with zipped.open(item) as source, path.open("xb") as dest:
            shutil.copyfileobj(source, dest)
        if name.startswith(("bin/", "libexec/")):
            path.chmod(0o755)
