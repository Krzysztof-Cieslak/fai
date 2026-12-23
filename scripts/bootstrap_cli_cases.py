"""Run CLI, editor and native integration assertions against the installed self-build."""

import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

from bootstrap_native import check
import bootstrap_rebuild as rebuild
import compiler


CLIENT = "/kit/bin/fai"
MARKER = b"FAI_BOOTSTRAP_TEST_CLIENT: completed"
NATIVE = {
    "concurrency": ("aot_built_concurrent_program_runs", "aot_concurrent_program_runs_on_a_single_worker"),
    "net": ("aot_built_tcp_echo_runs",),
}


def suites(root):
    # Adding a CLI integration binary must change the reviewed inventory.
    targets = {}
    support = (root / "crates/fai-cli/tests/support/mod.rs").read_text(encoding="utf-8")
    check('env!("CARGO_BIN_EXE_fai")' in support and 'std::env::var("FAI_BOOTSTRAP_TEST_CLIENT")' in support,
          "CLI integration tests must select the assembled client")
    for path in sorted((root / "crates/fai-cli/tests").glob("*.rs")):
        check("support::client()" in path.read_text(encoding="utf-8"),
              f"{path}: verify how this test invokes the compiler")
        targets[f"fai-cli::{path.stem}"] = path
    for name in ("cli", "native", *NATIVE):
        targets[f"fai-tests::{name}"] = root / f"crates/fai-tests/tests/{name}.rs"
    for path in sorted((root / "crates/fai-lsp/tests").glob("*.rs")):
        targets[f"fai-lsp::{path.stem}"] = path
    return targets


def artifacts(root, profile, targets):
    # Use the current Cargo invocation as the sole authority on binary
    # identity. Several versions of a test can coexist in target/*/deps.
    args = ["cargo", "test", "--locked", "--no-run", "--profile", profile,
            "--message-format=json-render-diagnostics"]
    for package in sorted({group.partition("::")[0] for group in targets}):
        args.extend(["-p", package])
    for name in sorted({path.stem for path in targets.values()}):
        args.extend(["--test", name])
    raw = subprocess.check_output(args, cwd=root, env={**os.environ, "FAI_BUILD_PROFILE": profile},
                                  timeout=3600)
    names = {path: name for name, path in targets.items()}
    result = {}
    for item in map(json.loads, raw.splitlines()):
        if item["reason"] != "compiler-artifact" or not item.get("executable"):
            continue
        target = item["target"]
        key = names.get(Path(target["src_path"]))
        if key and target["kind"] == ["test"]:
            check(key not in result, f"two test binaries for {key}")
            result[key] = rebuild.regular(Path(item["executable"]))
    check(targets.keys() == result.keys(), f"missing integration binaries: {targets.keys() - result.keys()}")
    return result


def invocation(binary, version):
    """Find the absolute path compiled into the unmodified CLI test."""
    text = binary.with_suffix(".d").read_text(encoding="utf-8")
    paths = re.findall(r"^# env-dep:CARGO_BIN_EXE_fai=(.*)$", text, re.M)
    check(paths == [str(binary.parent.parent / "fai")], "unexpected Cargo CLI path")
    versions = re.findall(r"^# env-dep:CARGO_PKG_VERSION=(.*)$", text, re.M)
    check(not versions or versions == [version], "test and compiler versions differ")
    return Path(paths[0])


def command(root, kit, name, binary, version):
    # Keep the Cargo executable path inside the disposable namespace.
    # No host binary is replaced. The publish tests use private file://
    # repositories, and network tests only have their own loopback device.
    crate = root / "crates" / name.partition("::")[0]
    args = ["/usr/bin/bwrap", "--unshare-all", "--unshare-user", "--disable-userns",
            "--die-with-parent", "--new-session", "--clearenv", "--cap-drop", "ALL",
            "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--dir", "/tmp/home",
            "--ro-bind", "/usr", "/usr", "--symlink", "usr/lib", "/lib",
            "--symlink", "usr/lib64", "/lib64", "--symlink", "usr/bin", "/bin"]
    for item in ("passwd", "group", "hosts", "ld.so.cache", "localtime", "alternatives"):
        path = Path("/etc") / item
        if path.exists():
            args.extend(["--ro-bind", path, path])
    env = {"HOME": "/tmp/home", "FAI_HOME": "/tmp/fai-home", "FAI_RUNTIME_DIR": "/tmp/runtime",
           "FAI_CACHE_DIR": "/tmp/cache", "FAI_TOOLCHAIN_DIR": "/tmp/toolchains",
           "PATH": "/usr/bin:/bin", "TZ": "UTC", "LC_ALL": "C.UTF-8", "LANG": "C.UTF-8",
           "TERM": "dumb", "FAI_WORKERS": "1", "RAYON_NUM_THREADS": "1",
           "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0",
            "INSTA_WORKSPACE_ROOT": str(root), "INSTA_UPDATE": "no"}
    if name.startswith("fai-cli::"):
        original = invocation(binary, version)
        args.extend(["--dir", crate, "--dir", original.parent, "--symlink", CLIENT, original])
    else:
        env["FAI_BOOTSTRAP_TEST_CLIENT"] = CLIENT
        args.extend(["--ro-bind", crate, crate, "--ro-bind", root / "Cargo.toml", root / "Cargo.toml"])
    for key, value in env.items():
        args.extend(["--setenv", key, value])
    return [*args, "--ro-bind", root / "samples", root / "samples",
            "--ro-bind", kit, "/kit", "--ro-bind", binary, "/tests/suite", "--chdir", crate, "--"]


def passed(group, name, status, log):
    return (status == 0 and f"test {name} ... ok\n".encode() in log
            and b"test result: ok. 1 passed; 0 failed; 0 ignored;" in log
            and b"skipping:" not in log and (group.startswith("fai-cli::") or MARKER in log))


def exercise(root, kit, group, binary, names, identity, folder):
    folder.mkdir()
    prefix = command(root, kit, group, binary, identity["version"])
    client = invocation(binary, identity["version"]) if group.startswith("fai-cli::") else CLIENT
    info = json.loads(subprocess.check_output([*prefix, client, "build-info"], timeout=30))
    check(info == identity, f"{group}: integration executable resolves to a different installation")
    args = [*prefix, "/tests/suite", "--test-threads=1", "--exact"]
    if not group.startswith("fai-cli::"):
        # Observe invocation receipts without mixing them into the captured
        # compiler stdout and stderr asserted by each test.
        args.append("--show-output")
    results = {}
    for number, name in enumerate(names):
        try:
            task = subprocess.run([*args, name], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT, timeout=240)
            status, raw = task.returncode, task.stdout
        except subprocess.TimeoutExpired as error:
            status, raw = None, error.stdout or b""
        log = folder / f"{number:03}.txt"
        log.write_bytes(raw)
        ok = passed(group, name, status, raw)
        results[name] = {"passed": ok, "status": status, "sha256": compiler.file_digest(log),
                         "log": log.name, "receipts": raw.count(MARKER)}
        if not ok:
            print(f"{group}::{name}: failed, see {log}", flush=True)
    rebuild.write(folder / "cases.json", results)
    count = sum(item["passed"] for item in results.values())
    print(f"{group}: {count}/{len(names)} installed-client tests passed", flush=True)
    return results


def run(root, kit, profile, directory, manifest):
    import bootstrap_cases as cases

    targets = suites(root)
    binaries = artifacts(root, profile, targets)
    source = compiler.source_id(root)
    identity = json.loads(subprocess.check_output([kit / "bin/fai", "build-info"], timeout=30))
    check(identity["version"] and identity["toolBuildId"] == compiler.file_digest(kit / "candidate.json")
          and identity["sourceId"] == manifest["sources"] == rebuild.digest(
              [source, rebuild.inventory(root / "compiler/src")]), "incorrect installed compiler")
    tests = {name: cases.list_tests(path) for name, path in binaries.items()}
    for module, selected in NATIVE.items():
        group = f"fai-tests::{module}"
        check(set(selected) <= set(tests[group]), f"missing native {module} client cases")
        tests[group] = list(selected)
    inventory = sorted(f"{name}::{test}" for name, entries in tests.items() for test in entries)
    check(len(set(inventory)) == len(inventory), "duplicate client test identity")
    (directory / "clients.txt").write_text("\n".join(inventory) + "\n", encoding="utf-8")
    expected = (root / "bootstrap/client-cases.txt").read_text(encoding="utf-8").splitlines()
    check(inventory == expected, f"client test selection changed: {sorted(set(inventory) ^ set(expected))[:8]}")
    data = {"compiler": identity, "manifest": manifest, "count": len(inventory),
            "cases": rebuild.digest(inventory), "binaries": {}}
    errors = []
    for group, binary in sorted(binaries.items()):
        before = compiler.file_digest(binary)
        folder = directory / group.replace("::", "-")
        results = exercise(root, kit, group, binary, tests[group], identity, folder)
        errors.extend(group + "::" + key for key, record in results.items() if not record["passed"])
        check(before == compiler.file_digest(binary), f"{group} changed during replay")
        data["binaries"][group] = {"source": compiler.file_digest(targets[group]),
                                   "executable": before, "results": rebuild.digest(results),
                                   "count": len(results)}
    rebuild.write(directory / "reports.json", data)
    check(not errors, f"installed client failures: {errors}")
    return data


def qualify(root, inputs, binary, directory):
    import bootstrap
    import bootstrap_portable as portable

    directory.mkdir()
    profile = inputs.metadata["compiler"]["profile"]
    tools = bootstrap.rust_tools(profile)
    check(compiler.file_digest(tools["fai-clif-adapter"]) == compiler.file_digest(inputs.adapter),
          "different native adapter for client tests")
    with tempfile.TemporaryDirectory(dir=directory) as temporary:
        cli, manifest = portable.assemble(binary, Path(temporary), inputs.sdk, inputs.metadata,
                                          tools, inputs.files)
        check(manifest["compiler"] == compiler.file_digest(binary), "different compiler in installation")
        return run(root, cli.parent.parent, profile, directory, manifest)
