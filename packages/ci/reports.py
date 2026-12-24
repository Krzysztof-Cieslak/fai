#!/usr/bin/env python3
"""Account for every selected package and service suite in Fai's JUnit reports."""

import json
import math
import os
from pathlib import Path
import sys
import xml.etree.ElementTree as ET


def expected_reports(checks, integrations, linux):
    names = set(checks)
    if "process" in integrations:
        names.add("process-interop")
    if {"postgres", "postgres-examples"}.intersection(integrations):
        names.add("postgres-plain")
        if linux:
            names.add("postgres-tls")
    return names


def summarize(directory, expected, output):
    missing = expected.copy()
    issues = []
    total = failed = skipped = 0
    print("## Package tests\n\n| Suite | Tests | Failed | Skipped | Seconds |\n|---|---:|---:|---:|---:|", file=output)
    for file in sorted(directory.glob("*.xml")):
        if file.stem not in expected:
            issues.append(f"Unexpected report: {file.name}")
            continue
        missing.remove(file.stem)
        try:
            root = ET.parse(file).getroot()
            cases = root.findall("testsuite/testcase")
            errors = [case for case in cases if case.find("failure") is not None or case.find("error") is not None]
            skips = sum(case.find("skipped") is not None for case in cases)
            seconds = float(root.attrib["time"])
            if (root.tag != "testsuites" or root.find("testsuite") is None or not math.isfinite(seconds) or seconds < 0
                    or int(root.attrib["tests"]) != len(cases) or int(root.attrib["skipped"]) != skips
                    or int(root.attrib["failures"]) != len(root.findall("testsuite/testcase/failure"))
                    or int(root.attrib["errors"]) != len(root.findall("testsuite/testcase/error"))):
                raise ValueError("inconsistent Fai test totals")
        except (ET.ParseError, KeyError, OSError, ValueError) as error:
            issues.append(f"{file.name}: {error}")
            continue
        total += len(cases)
        failed += len(errors)
        skipped += skips
        print(f"| {file.stem} | {len(cases)} | {len(errors)} | {skips} | {seconds:.2f} |", file=output)
        for case in errors:
            issues.append(f"{file.stem}: {case.get('name', 'unnamed test')}")
    print(f"\n**{total - failed - skipped} passed**, **{failed} failed**, {skipped} skipped", file=output)
    if missing:
        issues.append("Missing reports: " + ", ".join(sorted(missing)))
    for issue in issues:
        print(f"- {issue}", file=output)
    return not issues


if __name__ == "__main__":
    expected = expected_reports(json.loads(os.environ["CI_PACKAGE_CHECKS"]), json.loads(os.environ["CI_PACKAGES"]),
                                sys.platform == "linux")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as output:
        if not summarize(Path(sys.argv[1]), expected, output):
            sys.exit("Package tests failed or produced incomplete reports; see the job summary.")
