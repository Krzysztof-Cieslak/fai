#!/usr/bin/env python3
"""Content-addressed, relocatable Fai compiler bundles (Python 3.11+)."""

from contextlib import contextmanager
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PROFILE = "package-dev"
PROFILES = (PROFILE, "ci")
SCHEMA = 1

# Bootstrap utilities import this module too. Keep one identity and one
# exception type when the command itself is the entry point.
if __name__ == "__main__":
    sys.modules["compiler"] = sys.modules[__name__]


class BundleError(RuntimeError):
    """A compiler bundle is absent, incompatible, or incomplete."""


def source_files(root=ROOT):
    spec = json.loads((root / "scripts/compiler-inputs.json").read_text())
    if spec["schemaVersion"] != SCHEMA:
        raise BundleError("unsupported compiler input manifest")
    paths = {root / name for name in spec["files"]}
    for name in spec["trees"]:
        tree = root / name
        if not tree.exists():
            continue
        for directory, dirs, files in os.walk(tree):
            dirs[:] = sorted(d for d in dirs if d not in spec["ignoredDirectories"])
            if any((Path(directory) / name).is_symlink() for name in dirs):
                raise BundleError("compiler source directories must not be symlinks")
            paths.update(
                Path(directory) / name for name in files
                if not any(name.endswith(suffix) for suffix in spec["ignoredSuffixes"])
            )
    return sorted(paths, key=lambda path: path.relative_to(root).as_posix())


def source_id(root=ROOT):
    digest = hashlib.sha256(b"fai-tool-sources-v1\0")
    for path in source_files(root):
        if path.is_symlink():
            raise BundleError("compiler source files must not be symlinks")
        name = path.relative_to(root).as_posix().encode("utf-8")
        content = path.read_bytes()
        digest.update(struct.pack("<Q", len(name)))
        digest.update(name)
        digest.update(struct.pack("<Q", len(content)))
        digest.update(content)
    return digest.hexdigest()


def host():
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    system = platform.system()
    if system == "Linux":
        libc, version = platform.libc_ver()
        # libc_ver may describe the Python binary's minimum symbol version.
        # The compiler links against the running host's libc instead.
        try:
            running = os.confstr("CS_GNU_LIBC_VERSION")
            if running:
                libc, version = running.split()
        except (AttributeError, OSError, ValueError):
            pass
        if libc != "glibc":
            raise BundleError("automatic compiler bundles currently require glibc on Linux")
        return f"{arch}-unknown-linux-gnu", f"linux-{arch}-{libc}-{version}"
    if system == "Darwin":
        return f"{arch}-apple-darwin", f"macos-{arch}-{platform.mac_ver()[0]}"
    if system == "Windows":
        return f"{arch}-pc-windows-msvc", f"windows-{arch}-msvc"
    raise BundleError(f"unsupported compiler host: {system}/{arch}")


def build_environment(environ=None):
    environ = os.environ if environ is None else environ
    exact = {"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTUP_TOOLCHAIN", "RUSTC", "RUSTC_WRAPPER",
             "RUSTC_WORKSPACE_WRAPPER", "RUSTC_BOOTSTRAP", "CC", "CFLAGS", "AR", "CXX", "CXXFLAGS",
             "LDFLAGS", "MACOSX_DEPLOYMENT_TARGET", "SDKROOT", "DEVELOPER_DIR", "CARGO_BUILD_TARGET",
             "CARGO_BUILD_RUSTFLAGS"}
    prefixes = ("CARGO_PROFILE_", "CARGO_TARGET_", "CC_", "CFLAGS_", "AR_", "CXX_", "CXXFLAGS_")
    return {key: value for key, value in sorted(environ.items())
            if key != "CARGO_TARGET_DIR" and (key in exact or key.startswith(prefixes))}


def identity(root=ROOT, environ=None, host_info=None, profile=PROFILE):
    if profile not in PROFILES:
        raise BundleError(f"unsupported compiler bundle profile: {profile}")
    target, compatibility = host() if host_info is None else host_info
    spec = json.loads((root / "scripts/compiler-inputs.json").read_bytes())
    # Historical Rust checkouts have no compiler package. Their frozen bundle
    # format stays readable for independent comparisons.
    hosted = spec.get("selfHosted") is True
    if root == ROOT and not hosted:
        raise BundleError("the active toolchain must use the self-hosted compiler")
    if hosted:
        import self_hosted
        source = self_hosted.sources(root)
    else:
        source = source_id(root)
    result = {"schemaVersion": SCHEMA, "sourceId": source, "target": target,
              "compatibility": compatibility, "profile": profile,
              "environment": build_environment(environ)}
    if hosted:
        result.update(implementation="fai", producer=self_hosted.PRODUCER,
                      project={name: file_digest(root / "compiler" / name)
                               for name in ("fai.toml", "fai.lock", "bench/QueryWork.fai")})
    result["key"] = hashlib.sha256(json.dumps(result, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    return result


def native_key(expected, root=ROOT):
    """Identify the client, SDK exporter and adapter independently of the Fai sources."""
    inputs = ["native-v1", source_id(root), expected["target"], expected["compatibility"],
              expected["profile"], expected["environment"]]
    return hashlib.sha256(json.dumps(inputs, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def cache_paths(cache, expected, root=ROOT):
    import self_hosted
    producer = self_hosted.pinned(root, expected["target"])["buildInfo"]["toolBuildId"]
    native = native_key(expected, root)
    directory = cache / expected["key"]
    return {"key": expected["key"], "cacheDir": str(directory), "binary": str(client_path(directory, expected)),
            "artifactName": f"fai-compiler-{expected['key']}",
            "producerKey": producer, "producerDir": str(cache / "producers" / producer),
            "nativeKey": native, "nativeDir": str(cache / "native" / native)}


def cache_root():
    if "FAI_COMPILER_CACHE" in os.environ:
        return Path(os.environ["FAI_COMPILER_CACHE"]).expanduser().resolve()
    base = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache"))
    if os.name == "nt":
        base = Path(os.environ.get("LOCALAPPDATA", base))
    return base / "fai" / "compilers"


def executable_name(expected):
    return "fai.exe" if "windows" in expected["target"] else "fai"


def client_path(directory, expected):
    if expected.get("implementation") == "fai":
        directory /= "bin"
    return directory / executable_name(expected)


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def validate(directory, expected, checksums=True):
    try:
        manifest = json.loads((directory / "manifest.json").read_text())
        if manifest["identity"] != expected:
            raise BundleError("compiler bundle identity does not match this checkout and host")
        info = manifest["buildInfo"]
        if (info["sourceId"] != expected["sourceId"] or info["target"] != expected["target"]
                or info["profile"] != expected["profile"] or info["debugAssertions"] is not True):
            raise BundleError("compiler provenance does not match the requested bundle")
        if expected.get("implementation") == "fai":
            import self_hosted
            paths = self_hosted.files(directory, expected["target"])
            required = self_hosted.verify_identity(directory, info)
            if paths.keys() != required.keys() or manifest["files"] != required:
                raise BundleError("unexpected files in the self-hosted compiler bundle")
            self_hosted.verify_build(info, manifest["selfBuild"], pinned=self_hosted.pinned(ROOT, info["target"]))
            return client_path(directory, expected)
        name = executable_name(expected)
        if set(manifest["files"]) != {name}:
            raise BundleError("unexpected files in compiler bundle manifest")
        binary = directory / name
        entry = manifest["files"][name]
        if binary.is_symlink() or binary.stat().st_size != entry["size"]:
            raise BundleError("compiler bundle is incomplete")
        if checksums and file_digest(binary) != entry["sha256"]:
            raise BundleError("compiler bundle checksum mismatch")
        return binary
    except (OSError, KeyError, TypeError, ValueError, AttributeError) as error:
        raise BundleError(f"invalid compiler bundle at {directory}: {error}") from error


@contextmanager
def bundle_lock(cache, key):
    cache.mkdir(parents=True, exist_ok=True)
    with (cache / f".{key}.lock").open("a+b") as stream:
        if os.name == "nt":
            import msvcrt
            stream.seek(0, os.SEEK_END)
            if stream.tell() == 0:
                stream.write(b"\0")
                stream.flush()
            stream.seek(0)
            while True:
                try:
                    msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
                    break
                except OSError:
                    time.sleep(0.1)
        else:
            import fcntl
            fcntl.flock(stream, fcntl.LOCK_EX)
        try:
            yield
        finally:
            if os.name == "nt":
                stream.seek(0)
                msvcrt.locking(stream.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(stream, fcntl.LOCK_UN)


def install(directory, cache, expected):
    validate(directory, expected)
    destination = cache / expected["key"]
    if destination.exists():
        try:
            return validate(destination, expected)
        except BundleError:
            pass
        shutil.rmtree(destination)
    directory.rename(destination)
    return client_path(destination, expected)


def restore(archive, cache, expected):
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".restore-", dir=cache) as temporary:
        directory = Path(temporary) / "bundle"
        directory.mkdir()
        with zipfile.ZipFile(archive) as zipped:
            if expected.get("implementation") == "fai":
                import self_hosted
                self_hosted.unpack(zipped, directory, expected["target"])
                return install(directory, cache, expected)
            names = zipped.namelist()
            allowed = {"manifest.json", executable_name(expected)}
            if set(names) != allowed or len(names) != len(allowed):
                raise BundleError("unexpected or unsafe compiler archive members")
            for name in names:
                with zipped.open(name) as source, (directory / name).open("wb") as destination:
                    shutil.copyfileobj(source, destination)
        binary = directory / executable_name(expected)
        binary.chmod(0o755)
        return install(directory, cache, expected)


def build_environment_for(expected):
    environment = {**os.environ, "FAI_BUILD_PROFILE": expected["profile"]}
    if environment.get("CARGO_BUILD_TARGET", expected["target"]) != expected["target"]:
        raise BundleError("compiler bootstrap requires a native target")
    return environment


def built_binary(root, expected, environment):
    target = Path(environment.get("CARGO_TARGET_DIR", root / "target"))
    if not target.is_absolute():
        target = root / target
    if "CARGO_BUILD_TARGET" in environment:
        target /= environment["CARGO_BUILD_TARGET"]
    return target / expected["profile"] / executable_name(expected)


def store_built(cache, expected, environment, root=ROOT, *, cache_native=False):
    if identity(root, profile=expected["profile"]) != expected:
        raise BundleError("compiler inputs changed during the build; retry with the new inputs")
    if expected.get("implementation") == "fai":
        import self_hosted
        seed = self_hosted.producer(root, expected["target"], cache)
        if cache_native:
            tools = self_hosted.cached_tools(root, environment, expected, cache)
        else:
            tools = self_hosted.native_tools(root, environment, expected["profile"], expected["target"])
        with tempfile.TemporaryDirectory(prefix=".build-", dir=cache) as temporary:
            directory = Path(temporary) / "bundle"
            info, proof = self_hosted.build_kit(root, directory, tools, seed, expected["target"], environment)
            manifest = {"identity": expected, "buildInfo": info, "selfBuild": proof,
                        "files": self_hosted.verify_identity(directory, info)}
            if identity(root, profile=expected["profile"]) != expected:
                raise BundleError("compiler inputs changed during self-build; retry with the new inputs")
            (directory / "manifest.json").write_text(json.dumps(manifest, sort_keys=True, indent=2) + "\n")
            return install(directory, cache, expected)
    binary = built_binary(root, expected, environment)
    info = json.loads(subprocess.check_output([str(binary), "build-info"], cwd=root, text=True))
    manifest = {"identity": expected, "buildInfo": info,
                "files": {binary.name: {"size": binary.stat().st_size, "sha256": file_digest(binary)}}}
    with tempfile.TemporaryDirectory(prefix=".build-", dir=cache) as temporary:
        directory = Path(temporary) / "bundle"
        directory.mkdir()
        shutil.copy2(binary, directory / binary.name)
        (directory / "manifest.json").write_text(json.dumps(manifest, sort_keys=True, indent=2) + "\n")
        return install(directory, cache, expected)


def build(cache, expected, root=ROOT, *, cache_native=False):
    environment = build_environment_for(expected)
    print(f"Building Fai compiler {expected['key'][:12]} ({expected['profile']})", file=sys.stderr)
    if expected.get("implementation") != "fai":
        subprocess.run(["cargo", "build", "--locked", "--profile", expected["profile"], "-p", "fai-cli"],
                       cwd=root, env=environment, stdout=sys.stderr, check=True)
    elif not cache_native:
        import self_hosted
        self_hosted.native_graph(root, environment)
    return store_built(cache, expected, environment, root, cache_native=cache_native)


def build_tests(nextest_profile, root=ROOT, cache=None):
    """Build the test graph once and retain its compiler for native package checks."""
    if nextest_profile not in {"unit", "cross-os"}:
        raise BundleError(f"unsupported test-build selection: {nextest_profile}")
    cache = cache_root() if cache is None else cache
    expected = identity(root, profile="ci")
    environment = build_environment_for(expected)
    selection = []
    if nextest_profile == "cross-os":
        import cross_os
        try:
            selection = cross_os.cargo_args(root, environment)
        except (KeyError, ValueError) as error:
            raise BundleError(f"invalid cross-os build selection: {error}") from error
    with bundle_lock(cache, expected["key"]):
        if expected.get("implementation") == "fai":
            import self_hosted
            self_hosted.native_graph(root, environment)
            self_hosted.producer(root, expected["target"], cache)
        subprocess.run(["cargo", "nextest", "run", *selection, "--locked", "--cargo-profile", "ci",
                        "--profile", nextest_profile, "--no-run"],
                       cwd=root, env=environment, stdout=sys.stderr, check=True)
        return store_built(cache, expected, environment, root)


def gh_json(path):
    return json.loads(subprocess.check_output(["gh", "api", path], text=True, stderr=subprocess.DEVNULL))


def acceptable_producer(run, metadata, root, event=None):
    if run["conclusion"] != "success" or run["path"] != ".github/workflows/ci.yml":
        return False
    if run["event"] == "push" and run["head_branch"] == metadata["default_branch"]:
        return True
    if event == "push" or run["event"] != "pull_request" or run["head_repository"]["id"] != metadata["id"]:
        return False
    return subprocess.run(["git", "merge-base", "--is-ancestor", run["head_sha"], "HEAD"],
                          cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0


def download(cache, expected, root=ROOT):
    """Reuse successful default-branch or ancestral same-repository PR bundles."""
    if not shutil.which("gh"):
        return None
    try:
        repo = subprocess.check_output(["gh", "repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"],
                                       cwd=root, text=True, stderr=subprocess.DEVNULL).strip()
        metadata = gh_json(f"repos/{repo}")
        artifacts = gh_json(f"repos/{repo}/actions/artifacts?name=fai-compiler-{expected['key']}&per_page=100")
        for artifact in artifacts["artifacts"]:
            if artifact["expired"]:
                continue
            run = gh_json(f"repos/{repo}/actions/runs/{artifact['workflow_run']['id']}")
            if not acceptable_producer(run, metadata, root, os.environ.get("GITHUB_EVENT_NAME")):
                continue
            with tempfile.TemporaryDirectory(prefix=".download-", dir=cache) as temporary:
                archive = Path(temporary) / "artifact.zip"
                with archive.open("wb") as output:
                    subprocess.run(["gh", "api", "--allow-escape-sequences", f"repos/{repo}/actions/artifacts/{artifact['id']}/zip"],
                                   stdout=output, stderr=subprocess.DEVNULL, check=True)
                # upload-artifact stores the portable zip as its one payload file.
                with zipfile.ZipFile(archive) as outer:
                    if outer.namelist() != ["compiler.zip"]:
                        continue
                    payload = Path(temporary) / "compiler.zip"
                    payload.write_bytes(outer.read("compiler.zip"))
                binary = restore(payload, cache, expected)
                print(f"Restored compiler bundle from run {run['id']}", file=sys.stderr)
                return binary
    except (subprocess.CalledProcessError, OSError, KeyError, ValueError, zipfile.BadZipFile, BundleError) as error:
        print(f"No reusable remote compiler bundle ({type(error).__name__})", file=sys.stderr)
    return None


def ensure(root=ROOT, cache=None, offline=False, no_build=False, profile=PROFILE, *, cache_native=False):
    cache = cache_root() if cache is None else cache
    expected = identity(root, profile=profile)
    try:
        return validate(cache / expected["key"], expected)
    except BundleError:
        pass
    with bundle_lock(cache, expected["key"]):
        try:
            return validate(cache / expected["key"], expected)
        except BundleError:
            pass
        if not offline:
            binary = download(cache, expected, root)
            if binary:
                return binary
        if no_build:
            raise BundleError(f"no compiler bundle for {expected['key']}")
        return build(cache, expected, root, cache_native=cache_native)


def pack(binary, output):
    directory = binary.parent
    if directory.name == "bin" and (directory.parent / "candidate.json").is_file():
        directory = directory.parent
        import self_hosted
        manifest = json.loads((directory / "manifest.json").read_bytes())
        expected = manifest["identity"]
        if validate(directory, expected) != binary:
            raise BundleError("wrong compiler for packaging")
        files = self_hosted.files(directory, expected["target"])
    else:
        files = {binary.name: binary}
    output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED) as zipped:
        zipped.write(directory / "manifest.json", "manifest.json")
        for name, path in sorted(files.items()):
            zipped.write(path, name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("key", "ensure", "pack", "restore", "build-tests", "fetch-producer", "check-graph"))
    parser.add_argument("--profile", choices=PROFILES, help="bundle profile (default: package-dev; build-tests: ci)")
    parser.add_argument("--test-profile", choices=("unit", "cross-os"), default="unit")
    parser.add_argument("--cache-dir", type=Path)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--no-build", action="store_true")
    parser.add_argument("--cache-native", action="store_true",
                        help="cache the native build tools separately when assembling a compiler")
    parser.add_argument("--archive", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--github-output", action="store_true")
    args = parser.parse_args()
    profile = args.profile or ("ci" if args.action == "build-tests" else PROFILE)
    if args.action == "build-tests" and profile != "ci":
        parser.error("build-tests requires the ci profile")
    cache = args.cache_dir.resolve() if args.cache_dir else cache_root()
    try:
        expected = identity(profile=profile)
        if args.action == "fetch-producer":
            import self_hosted
            print(self_hosted.producer(ROOT, expected["target"], cache, fetch=not args.offline))
            return
        if args.action == "check-graph":
            import self_hosted
            print(json.dumps(self_hosted.native_graph(ROOT, os.environ)))
            return
        if args.action == "key":
            paths = cache_paths(cache, expected)
            if args.github_output:
                with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
                    for name, value in paths.items():
                        print(f"{name}={value}", file=stream)
            else:
                print(json.dumps({**expected, **paths}, sort_keys=True))
            return
        if args.action == "build-tests":
            binary = build_tests(args.test_profile, cache=cache)
        elif args.action == "restore":
            if not args.archive:
                parser.error("restore requires --archive")
            with bundle_lock(cache, expected["key"]):
                binary = restore(args.archive, cache, expected)
        else:
            binary = ensure(cache=cache, offline=args.offline, no_build=args.no_build, profile=profile,
                            cache_native=args.cache_native)
            if args.action == "pack":
                if not args.output:
                    parser.error("pack requires --output")
                pack(binary, args.output)
        if args.action == "build-tests" and "GITHUB_ENV" in os.environ:
            with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as stream:
                print(f"FAI_BOOTSTRAP_TEST_CLIENT={binary}", file=stream)
        print(binary)
    except (BundleError, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, zipfile.BadZipFile) as error:
        print(f"compiler bundle: {error}", file=sys.stderr)
        raise SystemExit(1) from error


if __name__ == "__main__":
    main()
