#!/usr/bin/env python3
"""Exercise installed Fai package operations against isolated workspaces and local Git."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib


def git(directory, *args):
    return subprocess.check_output(["git", "-C", directory, *args], text=True, timeout=60).strip()


def write(path, source):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(source.encode())


def package(name, version="1.0.0", extra=""):
    return f"manifest-version = 1\n[package]\nname = '{name}'\nversion = '{version}'\n{extra}"


class Project:
    def __init__(self, client, root):
        self.root = root
        self.client = client
        self.cache = root / "cache"
        self.env = {**os.environ, "FAI_CACHE_DIR": str(self.cache), "FAI_HOME": str(root / "home"),
                    "FAI_TOOLCHAIN_DIR": str(root / "toolchains"), "FAI_RUNTIME_DIR": str(root / "runtime"),
                    "FAI_WORKERS": "2", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}
        for key in ("FAI_TOOLCHAIN", "FAI_TOOLCHAIN_DISPATCHED", "FAI_TOOLCHAIN_PROBE"):
            self.env.pop(key, None)

    def run(self, path, *args, code=0, machine=True):
        options = ["--message-format=json"] if machine else []
        result = subprocess.run([self.client, "-C", path, "--no-daemon", *options, *args],
                                env=self.env, cwd=self.root, capture_output=True, timeout=150)
        assert result.returncode == code, (args, result.returncode, result.stdout[:1024], result.stderr[:1024])
        if machine:
            return json.loads(result.stdout)
        return result.stdout.decode().strip()

    def issue(self, path, code, *args):
        result = self.run(path, *args, code=3)
        assert code in {issue["code"] for issue in result["diagnostics"]}, (args, code, result)
        return result["diagnostics"]

    def repository(self, name="origin", sha256=False):
        target = self.root / name
        target.mkdir()
        git(target, "init", "-q", "-b", "main", *(["--object-format=sha256"] if sha256 else []))
        git(target, "config", "user.name", "Fai Test")
        git(target, "config", "user.email", "test@example.invalid")
        git(target, "config", "core.autocrlf", "false")
        return target

    def local(self):
        ws = self.root / "space [one]"
        host = json.loads(subprocess.check_output([self.client, "build-info"], env=self.env))["target"]
        other = "aarch64-apple-darwin" if host != "aarch64-apple-darwin" else "x86_64-unknown-linux-gnu"
        write(ws / "fai.toml", f'manifest-version=1\nlock-targets=["{host}","{other}"]\n'
              '[workspace]\nmembers=["packages/*"]\n')
        app = ws / "packages/sample"
        lib = ws / "packages/dep"
        write(lib / "fai.toml", package("helper"))
        write(lib / "src/Library.fai", "module Library\npublic answer : Int\nlet answer = 42\nexample: false\n")
        write(app / "fai.toml", package("app", extra="\n# retained\n[dependencies]\nhelper = { path = '../dep' } # keep\n"))
        write(app / "src/Main.fai", "module Main\nimport helper.Library\nexample: Library.answer = 42\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString Library.answer)\n")
        write(app / "other/Invalid.fai", "module Invalid\nlet x = missing\n")
        assert self.run(ws, "resolve")["roots"] == ["packages/dep", "packages/sample"]
        lock = ws / "fai.lock"
        parsed = tomllib.loads(lock.read_text())
        assert len(parsed["graphs"]) == 4 and len(parsed["packages"]) == 2
        original = lock.read_bytes()
        assert self.run(ws, "check", "--package", "app", "--frozen")["ok"]
        assert self.run(app, "run", "--frozen", machine=False) == "42"
        assert self.run(app, "test", "--frozen")["passed"] == 1
        assert self.run(app, "deps", "why", "helper")["why"]
        assert lock.read_bytes() == original
        self.issue(app, "FAI0806", "update", "helper", "--locked")
        self.run(app, "update", "helper")
        self.run(ws, "add", "--package", "app", "--path", "../dep", "--as", "helper")
        source = (app / "fai.toml").read_text()
        assert "# keep" in source and "# retained" in source
        self.run(app, "remove", "helper")
        assert "helper" not in tomllib.loads((app / "fai.toml").read_text()).get("dependencies", {})
        added = self.run(app, "add", "--path", "../dep")
        assert any("added helper" in notice for notice in added["notices"])
        self.run(app, "check", "--frozen")
        write(app / "tests/Extra.fai", "module Extra\nexample: true\n")
        assert self.run(app, "test", "--frozen")["passed"] == 2
        write(lib / "fai.toml", package("helper", "1.1.0"))
        self.issue(app, "FAI0806", "check", "--locked")
        self.run(app, "resolve")
        before = lock.read_bytes()
        write(ws / "fai.local.toml", "manifest-version=1\n")
        assert self.run(app, "resolve")["context"] == "local"
        assert (ws / "fai.local.lock").is_file() and lock.read_bytes() == before
        assert self.run(app, "resolve", "--no-local")["context"] == "shared"
        cycle = self.root / "cycle"
        write(cycle / "fai.toml", package("root", extra="[dependencies]\nx={path='x'}\n"))
        write(cycle / "x/fai.toml", package("child", extra="[dependencies]\ny={path='..'}\n"))
        self.issue(cycle, "FAI0805", "resolve")
        write(cycle / "fai.toml", package("root", extra="[dev-dependencies]\nx={path='x'}\n"))
        assert self.run(cycle, "resolve")["ok"]
        write(cycle / "fai.toml", package("root") + "fai-version = '^1.2'\n")
        issue = self.issue(cycle, "FAI0803", "check")[0]
        assert issue["primary"]["file"] == "fai.toml" and issue["primary"]["start"]["line"] == 5, issue
        print("Workspace selection, locks, version checks, development scopes and edits passed", flush=True)

    def targets(self):
        folder = self.root / "targets"
        manifest = folder / "fai.toml"
        write(manifest, package("targets"))
        result = self.run(folder, "resolve", "--target", "x86_64-linux-gnu", "--target", "arm64-apple-darwin")
        expected = ["x86_64-unknown-linux-gnu", "aarch64-apple-darwin"]
        assert result["targets"] == expected, result
        assert [change["graphs"] for change in result["changes"]] == [[".@" + name] for name in expected]
        lock = folder / "fai.lock"
        before = lock.read_bytes()
        assert [row["target"] for row in tomllib.loads(before.decode())["graphs"]] == sorted(expected)
        self.run(folder, "resolve", "--target", expected[0], "--frozen")
        self.run(folder, "resolve", "--target", "arm64-apple-darwin", "--frozen")
        issue, = self.issue(folder, "FAI0800", "resolve", "--target", "x86_64-linux-invalid")
        assert issue["message"] == "Unrecognized environment: invalid", issue
        assert lock.read_bytes() == before
        write(manifest, "manifest-version=1\nlock-targets=['armv8r-none-eabihf','arm64-apple-darwin']\n"
                        "[package]\nname='targets'\nversion='1.0.0'\n")
        assert self.run(folder, "resolve")["targets"] == ["armv8r-none-eabihf", expected[1]]
        write(folder / "dep/fai.toml", package("helper"))
        added = self.run(folder, "add", "--path", "dep", "--target", "arm64-apple-darwin")
        assert added["targets"] == [expected[1]] and "helper" in tomllib.loads(manifest.read_text())["dependencies"]
        self.run(folder, "resolve", "--target", expected[1], "--frozen")
        print("Canonical CLI and manifest targets, dependency preview and frozen reuse passed", flush=True)

    def platform_selection(self):
        folder = self.root / "platform-selection"
        windows = "x86_64-pc-windows-msvc"
        linux = "x86_64-unknown-linux-gnu"
        write(folder / "fai.toml", f"manifest-version=1\nlock-targets=['{windows}','{linux}']\n"
                                   "[workspace]\nmembers=['lib/*']\n")
        write(folder / "lib/a/fai.toml", package("first", extra="supported-platforms=[{os='linux'}]\n"))
        write(folder / "lib/b/fai.toml", package("second", extra="supported-platforms=[{os='windows'}]\n"))
        write(folder / "lib/c/fai.toml", package("both"))
        result = self.run(folder, "resolve")
        assert result["roots"] == ["lib/b", "lib/c", "lib/a"], result
        assert [row["graphs"] for row in result["changes"]] == [
            ["lib/b@" + windows], ["lib/c@" + windows], ["lib/a@" + linux], ["lib/c@" + linux]]
        assert self.run(folder, "deps")["roots"] == result["roots"]
        write(folder / "lib/c/fai.toml", package("both", "1.0.1"))
        updated = self.run(folder, "resolve")
        assert [row["graphs"] for row in updated["changes"]] == [["lib/c@" + windows], ["lib/c@" + linux]]
        assert not self.run(folder, "resolve", "--frozen")["changes"]

    def locations(self):
        folder = self.root / "unicode"
        prefix = "manifest-version=1\n# λ\n  "
        source = prefix + "🌍=1\n"
        write(folder / "fai.toml", source)
        issue, = self.issue(folder, "FAI0802", "resolve")
        assert "line 3, column 3" in issue["message"], issue
        write(folder / "fai.toml", package("app"))
        write(folder / "fai.local.toml", source)
        issue, = self.issue(folder, "FAI0800", "resolve")
        assert issue["primary"] == {
            "file": "fai.local.toml", "byteStart": len(prefix.encode()), "byteEnd": len((prefix + "🌍").encode()),
            "start": {"line": 3, "column": 3}, "end": {"line": 3, "column": 4},
        }, issue
        assert not (folder / "fai.local.lock").exists()

    def dependency_edits(self):
        folder = self.root / "edits"
        manifest = folder / "fai.toml"
        for name in ("old", "new", "sibling"):
            write(folder / name / "fai.toml", package(name))
        write(manifest, package("edits", extra="[metadata]\nlabel='keep λ'\n"
                                               "[dependencies.lib]\npath='old'\nversion='^1.0.0'\n"))
        self.run(folder, "add", "--as", "lib", "--path", "new")
        result = tomllib.loads(manifest.read_text(encoding="utf-8"))
        assert result["metadata"] == {"label": "keep λ"}
        assert result["dependencies"] == {"lib": {"path": "new"}}
        self.run(folder, "resolve", "--frozen")
        source = ("dependencies = { lib.path='old', other={path='sibling'}, lib.version='^1.0.0' }\n"
                  + package("edits"))
        write(manifest, source)
        self.run(folder, "remove", "lib")
        assert tomllib.loads(manifest.read_text())["dependencies"] == {"other": {"path": "sibling"}}
        self.run(folder, "resolve", "--frozen")
        print("Subtable replacement and interleaved dotted dependency removal passed", flush=True)

    def matrix(self):
        root = self.root / "matrix"
        targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-apple-darwin",
                   "aarch64-apple-darwin", "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"]
        write(root / "fai.toml", f"manifest-version=1\nlock-targets={json.dumps(targets)}\n"
                                 "[workspace]\nmembers=['libs/*']\n")
        write(root / "libs/shared/fai.toml", package("shared"))
        extra = "[dependencies]\nshared={path='../shared'}\n[metadata]\nexample=[{a=[1,2]}, {a=[]}]\n"
        for i in range(32):
            write(root / f"libs/member-{i}/fai.toml", package(f"member-{i}", extra=extra))
        self.run(root, "resolve", "--offline")
        lock = root / "fai.lock"
        before = lock.read_bytes()
        graphs = tomllib.loads(before.decode())["graphs"]
        assert len(graphs) == 33 * len(targets) and all(sum(g["target"] == t for g in graphs) == 33 for t in targets)
        assert self.run(root, "resolve", "--frozen")["targets"] == targets
        assert lock.read_bytes() == before
        print("Reopened all 198 locked workspace graphs", flush=True)

    def git_sources(self):
        repo = self.repository()
        write(repo / "nested/fai.toml", package("library"))
        write(repo / "nested/src/Library.fai", "module Library\npublic number : Int\nlet number = 42\n")
        write(repo / "nested/data", "exact\n")
        git(repo, "add", ".")
        git(repo, "commit", "-qm", "Library")
        git(repo, "tag", "-a", "-m", "Library", "nested/v1.0.0")
        git(repo, "tag", "v9.0.0")
        first = git(repo, "rev-parse", "HEAD")
        app = self.root / "app"
        def manifest(selector):
            return package("consumer", extra=f"[dependencies]\nlib = {{ git = '{repo.as_uri()}', subdir = 'nested', {selector} }}\n")
        write(app / "fai.toml", manifest("version = '^1.0.0'"))
        write(app / "src/Main.fai", "module Main\nimport lib.Library\nexample: Library.number = 42\n")
        self.issue(app, "FAI0813", "resolve", "--offline")
        result = self.run(app, "resolve")
        assert result["changes"] and result["ok"], result
        lock = app / "fai.lock"
        data = tomllib.loads(lock.read_text())
        selected = next(row for row in data["packages"] if "rev" in row["source"])
        assert selected["source"]["rev"] == "sha1:" + first and selected["released"]
        assert self.run(app, "test", "--frozen")["passed"] == 1
        original = lock.read_bytes()
        write(repo / "nested/data", "changed\n")
        git(repo, "commit", "-qam", "Next")
        git(repo, "tag", "-f", "nested/v1.0.0")
        self.issue(app, "FAI0815", "update")
        assert lock.read_bytes() == original
        git(repo, "tag", "-f", "nested/v1.0.0", first)
        source = next((self.cache / "packages/sources").glob("*/tree/data"))
        assert source.read_bytes() == b"exact\n"
        write(source, "different")
        self.issue(app, "FAI0814", "check", "--frozen")
        assert self.run(app, "fetch")["ok"]
        assert source.read_bytes() == b"exact\n"
        assert self.run(app, "vendor")["ok"]
        vendor = app / "vendor"
        assert tomllib.loads((vendor / "fai-vendor.toml").read_text())["vendor-version"] == 1
        cached = self.cache.with_name("old-cache")
        self.cache.rename(cached)
        repo.rename(self.root / "disconnected")
        self.run(app, "check", "--frozen")
        vendored = next((vendor / "sources").glob("*/data"))
        write(vendored, "changed")
        self.issue(app, "FAI0820", "check", "--frozen")
        self.issue(app, "FAI0813", "check", "--frozen", "--no-vendor")
        if self.cache.exists():
            shutil.rmtree(self.cache)
        cached.rename(self.cache)
        self.run(app, "check", "--frozen", "--no-vendor")
        self.run(app, "vendor", "--offline")
        assert vendored.read_bytes() == b"exact\n"
        print("Git release identities, immutable snapshots, offline restoration and vendoring passed", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, required=True)
    parser.add_argument("--only", choices=["local", "git"])
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="fai-projects-") as directory:
        project = Project(args.fai.resolve(), Path(directory).resolve())
        if args.only != "git":
            project.local()
            project.targets()
            project.platform_selection()
            project.locations()
            project.dependency_edits()
            project.matrix()
        if args.only != "local":
            project.git_sources()


if __name__ == "__main__":
    main()
