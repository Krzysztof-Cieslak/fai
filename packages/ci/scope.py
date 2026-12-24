#!/usr/bin/env python3
"""Select package tests by comparing the two workspace revisions."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tomllib

import ci_workspace
import packages

METADATA = {"fai.toml", "fai.lock"}


def git(root, *arguments):
    return subprocess.check_output(["git", *arguments], cwd=root).decode("utf-8")


def catalog_at(root, revision):
    catalog = {}
    documents = {}
    files = git(root, "ls-tree", "-r", "--name-only", "-z", revision, "--", ".")
    for path in files.split("\0"):
        file = Path(path)
        if file.name in {packages.MANIFEST, packages.LEGACY_MANIFEST}:
            documents.setdefault(root / file.parent, {})[file.name] = git(root, "show", f"{revision}:./{path}")
    for directory, contents in documents.items():
        manifest = contents.get(packages.MANIFEST)
        if manifest is not None and "package" not in tomllib.loads(manifest):
            continue
        package = packages.from_documents(directory, manifest, contents.get(packages.LEGACY_MANIFEST))
        if package.name in catalog:
            raise packages.PackageError(f"duplicate source package: {package.name}")
        catalog[package.name] = package
    return packages.bind(catalog, root)


def documentation(path):
    path = path.lower()
    return (path in {"agents.md", "readme", "readme.md", "readme.txt", "llms.txt", "llm.txt", "license",
                     "license.md", "license.txt", "code_of_conduct.md", "contributing.md", "security.md", "changelog.md"}
            or (path.startswith("docs/") and path.endswith((".md", ".txt"))))


def package_change(relative, package):
    name = relative.as_posix()
    if documentation(name):
        return "docs"
    if name == packages.LEGACY_MANIFEST and package.source_roots is not None:
        return "integrations"
    if relative.suffix != ".fai" or package.source_roots is None:
        return "production"
    if name in package.entrypoints:
        return "local"
    roots = [(Path(value), kind) for kind, values in (("production", package.source_roots), ("local", package.test_roots))
             for value in values if relative.is_relative_to(Path(value))]
    if not roots:
        if any(name == integration.entry for integration in package.integrations):
            return "local"
        return "production"
    depth = max(len(path.parts) for path, _ in roots)
    return "production" if any(len(path.parts) == depth and kind == "production" for path, kind in roots) else "local"


def affected_sources(selected, current, previous):
    """Normal edges propagate library changes; development edges affect only that root."""
    selected = set(selected)
    while True:
        expanded = selected | {name for catalog in (current, previous) for name, package in catalog.items()
                               if selected.intersection(package.dependencies)}
        if expanded == selected:
            break
        selected = expanded
    return selected | {name for catalog in (current, previous) for name, package in catalog.items()
                       if selected.intersection(package.development)}


def all_packages(current, reason):
    names = packages.validate(current)
    return {"packages": names, "checks": names, "validate": True, "reasons": [reason]}


def classify(paths, current, previous, root=packages.ROOT, workspace_impact=None):
    production = set()
    local = set()
    integrations = set()
    reasons = set()
    for path in paths:
        if path in METADATA:
            production.update(current if workspace_impact is None else workspace_impact[0])
            reasons.add(f"package workspace: {path}")
            if workspace_impact is not None:
                reasons.update(workspace_impact[1])
            continue
        found = False
        for catalog in (current, previous):
            owner = None
            for package in catalog.values():
                directory = package.directory.relative_to(root) if package.directory.is_absolute() else package.directory
                if Path(path).is_relative_to(directory) and (not owner or len(directory.parts) > owner[0]):
                    owner = len(directory.parts), package, Path(path).relative_to(directory)
            if owner is None:
                continue
            found = True
            _, package, relative = owner
            kind = package_change(relative, package)
            if kind == "production":
                production.add(package.name)
            elif kind == "local":
                local.add(package.name)
            elif kind == "integrations":
                integrations.add(package.name)
            if kind != "docs":
                reasons.add(f"{kind}: {package.name}")
        if not found and not documentation(path):
            return all_packages(current, f"shared package input: {path}")
    checks = affected_sources(production, current, previous) | local
    ordered = packages.validate(current)
    return {"packages": [name for name in ordered if name in checks or name in integrations],
            "checks": [name for name in ordered if name in checks],
            "validate": bool(reasons), "reasons": sorted(reasons)}


def comparison(root, current, base, head):
    if not base or not base.strip("0"):
        return all_packages(current, "no comparison base")
    try:
        baseline = git(root, "merge-base", base, head).strip()
        # Treat both sides of a move as changes, even across the workspace boundary.
        changes = git(root, "diff", "--relative", "--name-only", "--no-renames", "-z", baseline, head, "--", ".")
        paths = changes.rstrip("\0").split("\0") if changes else []
        previous = catalog_at(root, baseline)
    except (subprocess.CalledProcessError, ValueError, packages.PackageError):
        return all_packages(current, "cannot establish the previous workspace")
    impact = None
    if METADATA.intersection(paths):
        def documents(revision):
            result = {}
            for path in METADATA:
                exists = git(root, "ls-tree", "--name-only", revision, "--", path)
                result[path] = tomllib.loads(git(root, "show", f"{revision}:./{path}")) if exists else None
            return result
        impact = ci_workspace.affected(documents(baseline), documents(head), current, previous, root)
    return classify(paths, current, previous, root, impact)


def scope(root, base, head="HEAD", *, stack_base=""):
    current = packages.discover(root)
    layer = comparison(root, current, base, head)
    if not stack_base or stack_base == base:
        return layer
    # Each comparison needs its own old catalog and lock graph. Merge the
    # affected roots in dependency order, preserving integration-only checks.
    combined = comparison(root, current, stack_base, head)

    def union(key):
        return packages.affected(current, layer[key] + combined[key], dependents=False)

    return {"packages": union("packages"), "checks": union("checks"),
            "validate": layer["validate"] or combined["validate"],
            "reasons": sorted(set(layer["reasons"]) | set(combined["reasons"]))}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default=os.environ.get("CHANGE_BASE"))
    parser.add_argument("--stack-base", default=os.environ.get("STACK_BASE", ""))
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--github-output", action="store_true")
    args = parser.parse_args()
    selected = scope(packages.ROOT, None if args.all else args.base, stack_base="" if args.all else args.stack_base)
    print(json.dumps(selected, indent=2))
    if args.github_output:
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            for name in ("packages", "checks", "validate"):
                print(f"{name}={json.dumps(selected[name], separators=(',', ':'))}", file=output)
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            print("### Package checks", file=summary)
            print(f"Contracts: {', '.join(selected['checks']) or '(none)'}\n", file=summary)
            print(f"Integrations: {', '.join(selected['packages']) or '(none)'}\n", file=summary)
            for reason in selected["reasons"]:
                print(f"- {reason}", file=summary)


if __name__ == "__main__":
    main()
