#!/usr/bin/env python3
"""Validate package release behavior only against disposable local Git remotes."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from client_packages import Project, git, package, write


class Publication(Project):
    def __init__(self, client, root):
        super().__init__(client, root)
        self.repo = self.repository("project")
        self.remote = root / "remote.git"
        self.remote.mkdir()
        git(self.remote, "init", "--bare", "-q")
        git(self.repo, "remote", "add", "origin", str(self.remote))
        version = json.loads(subprocess.check_output([client, "build-info"], env=self.env))["version"]
        self.constraint = f"fai-version = '^{version}'\n"
        write(self.repo / ".gitignore", ".fai/\nfai.local.toml\nfai.local.lock\n")
        write(self.repo / "fai.toml", package("library", extra=self.constraint))
        write(self.repo / "src/Library.fai", "module Library\npublic value : Int\nlet value = 42\nexample: value = 42\n")
        self.commit()
        git(self.repo, "tag", "v1.0.0")
        git(self.repo, "push", "-qu", "origin", "main", "--tags")

    def commit(self):
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-qm", "Package fixture")

    def verify(self):
        repo = self.repo
        head = git(repo, "rev-parse", "HEAD")
        before = (repo / "fai.toml").read_bytes()
        result = self.run(repo, "publish", "minor", "--plan", "--target", "arm64-apple-ios")
        assert result["status"] == "planned" and result["packages"][0]["version"] == "1.1.0"
        assert result["metadataTargets"] == ["aarch64-apple-ios"], result
        assert git(repo, "rev-parse", "HEAD") == head and (repo / "fai.toml").read_bytes() == before
        assert git(repo, "tag") == git(self.remote, "tag") == "v1.0.0"
        assert not git(repo, "status", "--porcelain")
        write(repo / "src/Library.fai", "module Library\npublic next : Int\nlet next = 1\n")
        self.issue(repo, "FAI0821", "publish", "patch", "--plan")
        write(repo / "fai.lock", "ignored by candidate validation\n")
        self.commit()
        published = self.run(repo, "publish", "patch")
        assert published["status"] == "published"
        assert published["commit"] == git(self.remote, "rev-parse", "refs/heads/main")
        assert published["commit"] == git(self.remote, "rev-parse", "refs/tags/v1.0.1")
        assert {"kind": "removed", "name": "library:Library.value"} in published["apiChanges"]
        assert (repo / "fai.lock").read_text() == "ignored by candidate validation\n"
        assert not (repo / ".fai/publish.json").exists()
        assert not git(repo, "status", "--porcelain")
        write(repo / "fai.toml", package("private", extra=self.constraint + "publish=false\n"))
        self.commit()
        self.issue(repo, "FAI0821", "publish", "patch", "--plan")
        assert git(self.remote, "rev-parse", "main") == published["commit"]

    def resume(self):
        repo = self.repo
        base = git(repo, "rev-parse", "HEAD")
        tree = git(repo, "rev-parse", "HEAD^{tree}")
        other = git(repo, "commit-tree", tree, "-p", base, "-m", "Concurrent remote edit")
        git(repo, "push", "-q", "origin", f"{other}:refs/heads/race")
        git(self.remote, "update-ref", "refs/heads/main", other)
        self.issue(repo, "FAI0823", "publish", "minor")
        receipt = json.loads((repo / ".fai/publish.json").read_bytes())
        pending = receipt["output"]["commit"]
        assert git(self.remote, "tag") == "v1.0.0"
        self.issue(repo, "FAI0824", "publish", "patch")
        self.issue(repo, "FAI0824", "publish", "--resume", "--branch", "other")
        git(self.remote, "update-ref", "refs/heads/main", base)
        git(repo, "tag", "-d", "v1.1.0")
        assert self.run(repo, "publish", "--resume")["commit"] == pending
        assert git(self.remote, "rev-parse", "refs/tags/v1.1.0") == pending
        assert git(repo, "rev-parse", "HEAD") == pending
        git(repo, "tag", "v1.1.1", base)
        self.issue(repo, "FAI0823", "publish", "patch")
        assert git(repo, "rev-parse", "v1.1.1") == base

    def batch(self):
        repo = self.repo
        write(repo / "fai.toml", "manifest-version=1\n[workspace]\nmembers=['json','web']\n")
        write(repo / "json/fai.toml", package("json", extra=self.constraint))
        write(repo / "json/src/Json.fai", "module Json\npublic value : Int\nlet value = 42\n")
        dep = f"[dependencies]\njson = {{git='{self.remote.as_uri()}', subdir='json', version='^1.1.0'}}\n"
        write(repo / "web/fai.toml", package("web", extra=self.constraint + dep))
        write(repo / "web/src/Web.fai", "module Web\nimport json.Json\npublic value : Int\nlet value = Json.value\nexample: value = 42\n")
        self.commit()
        git(repo, "push", "-q", "origin", "main")
        result = self.run(repo, "publish", "json=minor", "web=patch")
        assert git(self.remote, "rev-parse", "refs/tags/json/v1.1.0") == result["commit"]
        assert git(self.remote, "rev-parse", "refs/tags/web/v1.0.1") == result["commit"]
        assert dep in (repo / "web/fai.toml").read_text()

    def consumer(self):
        repo = self.repo
        url = self.remote.as_uri()
        write(repo / "dep/fai.toml", package("dep"))
        write(repo / "dep/src/Dep.fai", "module Dep\npublic oldValue : Int\nlet oldValue = 1\n")
        self.commit()
        git(repo, "tag", "dep/v1.0.0")
        write(repo / "dep/fai.toml", package("dep", "2.0.0"))
        write(repo / "dep/src/Dep.fai", "module Dep\npublic newValue : Int\nlet newValue = 2\n")
        dep = f"[dependencies]\ndep={{git='{url}',subdir='dep',version='^1.0.0'}}\n"
        write(repo / "helper/fai.toml", package("helper", extra=dep))
        write(repo / "helper/src/Helper.fai", "module Helper\n")
        self.commit()
        git(repo, "tag", "dep/v2.0.0")
        git(repo, "tag", "helper/v1.0.0")
        dev = f"[dev-dependencies]\nhelper={{git='{url}',subdir='helper',version='*'}}\n"
        write(repo / "fai.toml", package("library", extra=self.constraint + dep.replace("^1.0.0", "*") + dev))
        write(repo / "src/Library.fai", "module Library\nimport dep.Dep\npublic value : Int\nlet value = Dep.oldValue\n")
        self.commit()
        git(repo, "push", "-q", "origin", "main", "--tags")
        self.run(repo, "check", "--no-examples")
        base = git(repo, "rev-parse", "HEAD")
        diagnostics = self.issue(repo, "FAI0822", "publish", "patch", "--plan")
        assert "oldValue" in json.dumps(diagnostics) and git(repo, "rev-parse", "HEAD") == base


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, required=True)
    parser.add_argument("--only", choices=["verify", "resume", "batch", "consumer"])
    args = parser.parse_args()
    for name in ([args.only] if args.only else ["verify", "resume", "batch", "consumer"]):
        with tempfile.TemporaryDirectory(prefix="fai-publish-") as folder:
            fixture = Publication(args.fai.resolve(), Path(folder).resolve())
            getattr(fixture, name)()
            print(f"Local publication {name} passed", flush=True)


if __name__ == "__main__":
    main()
