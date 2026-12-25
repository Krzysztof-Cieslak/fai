#!/usr/bin/env python3
"""Check launcher dispatch, installation, leases and journal recovery in isolated homes."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from functools import partial
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import release

SUFFIX = ".exe" if os.name == "nt" else ""
BINARY = "bin/fai" + SUFFIX


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(json.dumps(data).encode())


def digest(data):
    return hashlib.sha256(data).hexdigest()


class Mirror(SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def mirror_release(directory, target, payload, hosted, *, damage=None):
    source = "producer.json" if hosted else "releases/0.2.0.json"
    manifest = json.loads((ROOT / "bootstrap" / source).read_bytes())
    row = manifest["targets"][target]
    manifest["targets"] = {target: row}
    folder = directory / "download" / manifest["tag"]
    folder.mkdir(parents=True, exist_ok=True)
    info = row["buildInfo"]
    files = {BINARY: payload.read_bytes(), "LICENSE": b"test"}
    if hosted:
        archive = "fai_runtime.lib" if SUFFIX else "libfai_runtime.a"
        inventory = {f"lib/{archive}": b"runtime", "runtime-abi.json": b"{}", "std/core/Prelude.fai": b"module Prelude"}
        files.update({"sdk/" + name: data for name, data in inventory.items()})
        sdk = {"schemaVersion": 1, "runtimeAbiVersion": 1, "archive": archive,
               "files": {name: digest(data) for name, data in inventory.items()}}
        files["sdk/manifest.json"] = json.dumps(sdk).encode()
        files["candidate.json"] = b"{}"
        info["toolBuildId"] = info["backendBuildId"] = digest(files["candidate.json"])
        for name, key in (("fai-compiler", "compilerSha256"), ("fai-clif-adapter", "adapterSha256")):
            files["libexec/" + name + SUFFIX] = name.encode()
            info["selfHosted"][key] = digest(name.encode())
        info["selfHosted"]["sdkSha256"] = digest(files["sdk/manifest.json"])
    files["metadata.json"] = json.dumps(info).encode()
    if damage:
        damage(files)
    artifact = row["compiler"]
    path = folder / artifact["name"]
    release.make_archive(path, files)
    artifact.update(size=path.stat().st_size, sha256=release.sha(path), executableSha256=release.sha(payload))
    write(folder / "release.json", manifest)
    if not hosted:
        write(directory / "latest/download/release.json", manifest)
    return manifest["version"]


def check(client, launcher, root, server):
    home = root / "Fai home"
    tools = root / "tools"
    env = {**os.environ, "FAI_HOME": str(home), "FAI_TOOLCHAIN_DIR": str(tools),
           "FAI_RELEASE_BASE_URL": f"http://127.0.0.1:{server.server_port}",
           "FAI_WORKERS": "2", "FAI_CACHE_DIR": str(root / "cache")}
    for name in ("FAI_TOOLCHAIN", "FAI_TOOLCHAIN_DISPATCHED", "FAI_TOOLCHAIN_PROBE"):
        env.pop(name, None)

    def call(*args, code=0, cwd=root, program=launcher):
        answer = subprocess.run([program, *args], cwd=cwd, env=env, text=True, encoding="utf-8",
                                capture_output=True, timeout=90)
        assert answer.returncode == code, (args, answer)
        return answer.stdout.strip() if code == 0 else answer.stderr.strip()

    identity = json.loads(call("installer", "--version", "--message-format=json"))
    target = identity["target"]
    assert identity["kind"] == "fai-installer"
    assert "did not report compiler" in call("toolchain", "register", launcher, code=3)
    payload = root / ("payload" + SUFFIX)
    subprocess.run([client, "build", "--no-daemon", HERE / "fixtures/ToolchainPayload.fai", "--out", payload],
                   cwd=root, check=True, env=env, timeout=120)

    def register(version):
        folder = root / f"external {version}"
        path = folder / BINARY
        path.parent.mkdir(parents=True)
        shutil.copy2(payload, path)
        write(folder / "metadata.json", {"version": version, "target": target, "toolBuildId": "test-build"})
        call("toolchain", "register", path)
        return folder

    first = register("1.0.0")
    second = register("2.0.0")
    call("toolchain", "default", "1.0.0")
    assert call("future", "--unknown", "--", "word with spaces") == "1.0.0|future|--unknown|--|word with spaces"
    assert call("+2.0.0", "other") == "2.0.0|other"
    project = root / "workspace"
    member = project / "apps" / "one"
    member.mkdir(parents=True)
    (member / "fai.toml").write_text("manifest-version=1\n[package]\nname='one'\n")
    (member / "Main.fai").write_text("module Main\n")
    (project / "fai.toml").write_text("# keep\nmanifest-version=1\n[workspace]\nmembers=['./apps/*']\n")
    call("toolchain", "pin", "2.0.0", cwd=member)
    assert (project / "fai.toml").read_text().startswith("# keep\n")
    assert "toolchain" not in (member / "fai.toml").read_text()
    assert call("check", member / "Main.fai").startswith("2.0.0|check|")
    assert json.loads(call("toolchain", "which", "--message-format=json", cwd=member))["result"]["reason"] == "project"
    assert "conflicts with project pin" in call("+1.0.0", "check", cwd=member, code=3)
    other = member / "legacy"
    other.mkdir()
    assert call("-C", other, "check").startswith("1.0.0|-C|")
    write(second / "metadata.json", {"version": "2.0.0", "target": target, "toolBuildId": "changed"})
    assert "registered compiler changed" in call("+2.0.0", "check", code=3)
    call("toolchain", "uninstall", "2.0.0")
    assert (second / BINARY).is_file() and (first / BINARY).is_file()

    mirror = root / "mirror"
    old = mirror_release(mirror, target, payload, False)
    new = mirror_release(mirror, target, payload, True)
    write(mirror / "index.json", [{"tag_name": "v" + old}, {"tag_name": "v" + new},
                                  {"tag_name": "v9.0.0", "draft": True}, {"tag_name": "packages/test/v1.0.0"}])
    assert call("toolchain", "list", "--available").splitlines() == [new, old]
    call("installer", "setup", "--version", new, "--no-modify-path")
    installed = home / BINARY
    assert call("check", program=installed) == "1.0.0|check"
    assert call("+" + new, "check", program=installed) == new + "|check"
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda _: call("toolchain", "install", old), range(2)))
    assert call("+" + old, "check") == old + "|check"
    slot = tools / f"{new}-{target}"
    record = json.loads((slot / "receipt.json").read_bytes())
    compiler = record["compiler"]
    transaction = tools / "transaction.json"
    stage = tools / ".fai-restore"
    slot.rename(stage)
    write(transaction, {"operation": "Install", "receipt": record, "stage": stage.name, "previous": None})
    inventory = tools / "installed.json"
    entries = json.loads(inventory.read_bytes())
    conflict = [{**item, "buildId": "other"} if item == compiler else item for item in entries["compilers"]]
    write(inventory, {"version": 1, "compilers": conflict})
    assert "registration changed" in call("toolchain", "default", old, code=3)
    assert transaction.exists() and stage.is_dir()
    write(inventory, entries)
    call("toolchain", "default", old)
    assert slot.is_dir() and not transaction.exists()
    if os.name != "nt":
        import fcntl
        lease = tools / "leases" / (digest(compiler["executable"].encode()) + ".lock")
        lease.parent.mkdir(exist_ok=True)
        with lease.open("wb") as stream:
            fcntl.flock(stream, fcntl.LOCK_SH)
            assert "in use" in call("toolchain", "uninstall", new, code=3)
            assert slot.is_dir() and not transaction.exists()
    (slot / BINARY).unlink()
    call("toolchain", "uninstall", new)
    assert not slot.exists()
    trash = tools / ".fai-trash-interrupted"
    trash.mkdir()
    (trash / "remaining").write_text("partial cleanup")
    write(transaction, {"operation": "Remove", "compiler": compiler, "trash": trash.name})
    call("toolchain", "default", old)
    assert not transaction.exists() and not trash.exists()
    assert "different default" in call("toolchain", "uninstall", old, code=3)

    staged = home / "updates" / "installer-recovery" / BINARY
    staged.parent.mkdir(parents=True)
    shutil.copy2(launcher, staged)
    journal = home / "installer.pending.json"
    write(journal, {"version": identity["version"], "source": str(staged), "previousSha256": None,
                    "sha256": release.sha(staged)})
    (home / "installer.json").unlink()
    call("installer", "upgrade")
    assert not journal.exists() and (home / "installer.json").is_file()

    def refuse(edit, expected):
        mirror_release(mirror, target, payload, True, damage=edit)
        before = inventory.read_bytes()
        reason = call("toolchain", "install", new, code=3)
        assert expected in reason, reason
        assert inventory.read_bytes() == before and not slot.exists()

    refuse(lambda files: files.update({"sdk/std/../../outside.fai": b"outside"}), "unexpected archive member")
    refuse(lambda files: files.update({"sdk/std/core/Prelude.fai": b"other"}), "Prelude.fai")
    refuse(lambda files: files.pop("libexec/fai-clif-adapter" + SUFFIX), "fai-clif-adapter")
    refuse(lambda files: files.update({"sdk/std/core/Extra.fai": b"other"}), "unexpected release archive")
    refuse(lambda files: files.update({BINARY: b"damaged"}), "checksum mismatch")
    print("Launcher selection, local releases, recovery, ownership and corruption checks passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, required=True)
    parser.add_argument("--launcher", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="fai-launcher-") as directory:
        root = Path(directory).resolve()
        handler = partial(Mirror, directory=str(root / "mirror"))
        with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                check(args.fai.resolve(), args.launcher.resolve(), root, server)
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    main()
