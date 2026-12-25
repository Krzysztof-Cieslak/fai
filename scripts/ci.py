#!/usr/bin/env python3
"""Route repository changes without loading the source-package workspace."""

import argparse
import json
import os
from pathlib import Path
import subprocess

import ci_stack
import ci_tooling


ROOT = Path(__file__).resolve().parents[1]
TOOLING_PATHS = {path: group for group, paths in ci_tooling.PATHS.items() for path in paths}
PUBLISHER_INPUTS = {"scripts/package_release.py", "scripts/release.py", "scripts/release-targets.json",
                    ".github/workflows/package-release.yml", "packages/ci/packages.py"}


def documentation(path):
    path = path.lower()
    if path == "docs/error_codes.md":
        # The installed client embeds the language error catalogue.
        return False
    return (path in {"agents.md", "readme", "readme.md", "readme.txt", "llms.txt", "llm.txt", "license",
                     "license.md", "license.txt", "code_of_conduct.md", "contributing.md", "security.md", "changelog.md"}
            or (path.startswith("docs/") and path.endswith((".md", ".txt"))))


def classify(paths):
    compiler = reporting = vscode = publication = False
    packages = "none"
    tooling = set()
    reasons = set()
    for path in paths:
        if path in PUBLISHER_INPUTS or path.startswith("scripts/package_release_tests/"):
            publication = True
        if path == ".github/workflows/packages.yml":
            packages = "all"
        elif path.startswith("packages/"):
            if packages == "none":
                packages = "changed"
        elif path in TOOLING_PATHS:
            group = TOOLING_PATHS[path]
            tooling.add(group)
            reasons.add(f"Python tooling: {group}")
        elif path.startswith("editors/vscode/"):
            vscode = True
            reasons.add("VS Code extension")
        elif path.startswith("scripts/performance_report/"):
            reporting = True
            reasons.add("report presentation")
        elif not documentation(path):
            compiler = True
            reasons.add(f"compiler/infrastructure: {path}")
    mode = ("compiler" if compiler else "tooling" if tooling else "reporting" if reporting
            else "vscode" if vscode else "packages" if packages != "none" else "docs")
    return {"mode": mode, "compiler": compiler, "reporting": reporting or compiler or "performance" in tooling,
            "vscode": vscode or compiler, "tooling": sorted(ci_tooling.TESTS if compiler else tooling),
            "packages": packages, "publication": publication, "reasons": sorted(reasons)}


def full(reason, *, release=False):
    return {"mode": "compiler", "compiler": True, "reporting": True, "vscode": True,
            "tooling": sorted(ci_tooling.TESTS), "packages": "none" if release else "all",
            "publication": not release, "reasons": [reason]}


def scope(root, base, head="HEAD", *, stack_base=""):
    if not base or not base.strip("0") or (stack_base and not stack_base.strip("0")):
        return full("no comparison base")
    try:
        # Deletion plus addition includes both paths of a rename across workflow boundaries.
        # Keep the layer diff even when the top reverts an earlier edit.
        paths = set()
        revisions = (base, stack_base) if stack_base and stack_base != base else (base,)
        for revision in revisions:
            changes = subprocess.check_output(["git", "diff", "--name-only", "-z", "--no-renames",
                                               "--merge-base", revision, head], cwd=root).decode("utf-8")
            paths.update(changes.split("\0"))
    except (subprocess.CalledProcessError, ValueError):
        return full("cannot compare revisions")
    return classify(filter(None, paths))


def summary(text):
    print(text)
    if "GITHUB_STEP_SUMMARY" in os.environ:
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
            stream.write(text + "\n")


def require(result, mode, compiler_flag, reporting_flag="false", vscode_flag="false", tooling_flag="[]"):
    if result != "success":
        raise ValueError(f"change classification did not succeed: {result}")
    if mode not in {"compiler", "packages", "tooling", "reporting", "vscode", "docs"} or compiler_flag != str(mode == "compiler").lower():
        raise ValueError("missing or inconsistent change classification outputs")
    if (reporting_flag not in {"true", "false"}
            or (mode in {"compiler", "reporting"} and reporting_flag != "true")
            or (mode in {"docs", "packages", "vscode"} and reporting_flag != "false")):
        raise ValueError("missing or inconsistent reporting selection")
    if (vscode_flag not in {"true", "false"}
            or (mode in {"compiler", "vscode"} and vscode_flag != "true")
            or (mode in {"docs", "packages"} and vscode_flag != "false")):
        raise ValueError("missing or inconsistent VS Code selection")
    tooling = ci_tooling.selection(tooling_flag)
    if ((mode == "tooling" and not tooling) or (mode in {"docs", "vscode", "reporting", "packages"} and tooling)
            or (mode == "compiler" and tooling != sorted(ci_tooling.TESTS))):
        raise ValueError("inconsistent Python-tooling selection")
    if "performance" in tooling and reporting_flag != "true":
        raise ValueError("performance tooling requires presentation checks")


def validated_selection(env):
    require(env.get("SCOPE_RESULT"), env.get("CI_MODE"), env.get("CI_COMPILER"), env.get("CI_REPORTING"),
            env.get("CI_VSCODE"), env.get("CI_TOOLING"))
    packages = env.get("PACKAGE_SCOPE")
    if (packages not in {"none", "changed", "all"} or (env["CI_MODE"] == "packages" and packages == "none")
            or (env["CI_MODE"] == "docs" and packages != "none")):
        raise ValueError("missing or inconsistent package workflow selection")
    ci_stack.validate(env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    classify_parser = sub.add_parser("scope")
    classify_parser.add_argument("--base", default=os.environ.get("CHANGE_BASE"))
    classify_parser.add_argument("--head", default="HEAD")
    classify_parser.add_argument("--github-output", action="store_true")
    classify_parser.add_argument("--stack", action="store_true", help="read native stack metadata from GitHub Actions")
    classify_parser.add_argument("--force-full", action="store_true")
    gate = sub.add_parser("require")
    gate.add_argument("--platform", choices=("ubuntu-latest", "macos-latest", "windows-latest"))
    verify = sub.add_parser("merge-point", help="verify the highest pull request in a proposed stack merge")
    verify.add_argument("number", type=int)
    args = parser.parse_args()
    try:
        if args.action == "merge-point":
            print(ci_stack.merge_point(args.number))
            return
        if args.action == "scope":
            selection = ci_stack.select(ROOT, os.environ) if args.stack and not args.force_full else ci_stack.Selection()
            result = (full("full compiler release verification", release=True) if args.force_full
                      else scope(ROOT, args.base, args.head, stack_base=selection.stack_base))
            result.update(coverage=selection.coverage, stack_base=selection.stack_base)
            print(json.dumps(result, sort_keys=True))
            if args.github_output:
                with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
                    for field in ("mode", "compiler", "reporting", "vscode", "tooling", "packages", "publication",
                                  "coverage", "stack_base"):
                        value = result[field]
                        print(f"{field}={value if isinstance(value, str) else json.dumps(value, separators=(',', ':'))}", file=stream)
                summary(f"### CI: {result['mode']} ({selection.coverage})\n\n{selection.reason}\n\n"
                        f"Package workflow: {result['packages']}\n\n"
                        + "\n".join(f"- {reason}" for reason in result["reasons"]))
            return
        validated_selection(os.environ)
        if args.platform:
            work = ci_stack.platform(os.environ, args.platform)
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
                for field, selected in work.items():
                    print(f"{field}={json.dumps(selected)}", file=stream)
            if work["deferred"]:
                summary(f"### CI: {os.environ['CI_COVERAGE']} stack layer, {args.platform} deferred\n\n"
                        "This Ubuntu job validated the selection. The stack tip runs the selected platform checks. "
                        "Rerun all jobs before merging through this PR.")
                return
        summary(f"### CI: {os.environ['CI_MODE']} ({os.environ['CI_COVERAGE']})\n\n"
                f"Compiler and native checks: {os.environ['CI_COMPILER']}\n\n"
                f"VS Code: {os.environ['CI_VSCODE']}\n\nPython tooling: {os.environ['CI_TOOLING']}")
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        parser.exit(1, f"CI: {error}\n")


if __name__ == "__main__":
    main()
