"""Compile and authenticate an isolated Fai reader for private IR and bounds fixtures."""

from collections import defaultdict, deque
import json
from pathlib import Path
import re
import subprocess
import tempfile

import bootstrap_bounds as bounds
import bootstrap_locality as locality
import bootstrap_shapes as shapes
import bootstrap_solver as solver
from bootstrap_native import check
from bootstrap_observations import Difference, same
import bootstrap_rebuild as rebuild
import bootstrap_services as services
import compiler


KINDS = locality.KINDS | shapes.KINDS | solver.KINDS | {bounds.KIND}
BINARIES = ("fai-codegen", "fai-core", "fai-rc", "fai-types")


def identify(name, case):
    if case["kind"] in solver.KINDS:
        solver.identify(name, case)
    elif case["kind"] in shapes.KINDS:
        shapes.identify(name, case)
    elif case["kind"] == bounds.KIND:
        check(name == "fai-core", "wrong bounds binary")
        bounds.identify(case)
    else:
        check(name == "fai-rc", "wrong ownership graph binary")
        locality.identify(case)


def frame(case):
    if case["kind"] in solver.KINDS:
        return solver.frame(case)
    if case["kind"] in shapes.KINDS:
        return "\t".join(["shape", case["name"], " ".join(shapes.tokens(case))])
    if case["kind"] == bounds.KIND:
        return "\t".join(["bounds", *bounds.frame(case)])
    return "locality\t" + locality.frames(case)


def project(case, row):
    if case["kind"] in solver.KINDS:
        return solver.project(case, row)
    if case["kind"] in shapes.KINDS:
        return shapes.project(case, row)
    if case["kind"] == bounds.KIND:
        return bounds.project(case, row)
    return locality.project(case, row)


def verify(case, evidence):
    driver = evidence["trace"]["driver"]
    check(set(driver) == {"compiler", "program", "sources"} and
          all(re.fullmatch("[a-f0-9]{64}", digest) for digest in driver.values()), "missing analysis driver identity")
    same("measured analysis answer", project(case, evidence["trace"]), evidence["answer"])
    same("Rust analysis assertion", case["expected"], evidence["answer"])
    return {case["kind"]: 1}


def observe(case, prepared):
    row = prepared[case["test"]].popleft()
    evidence = {"trace": row, "answer": project(case, row)}
    try:
        return verify(case, evidence), evidence
    except Difference as delta:
        return {}, {**evidence, "difference": vars(delta)}


def sources(root):
    driver = root / "bootstrap/fixtures/analysis"
    return [driver / "AnalysisChecks.fai", driver / "BoundsChecks.fai", driver / "LocalityChecks.fai",
            driver / "ShapeChecks.fai", driver / "SolverChecks.fai", driver / "LiteralChecks.fai",
            root / "compiler/tests/LocalityTests.fai", root / "compiler/tests/DataTests.fai",
            *services.compiler_files(root)[1:]]


def identity(root):
    return rebuild.digest({str(p.relative_to(root)): compiler.file_digest(p) for p in sources(root)})


def receipt(results, candidate, expected):
    """Every result, including each property trial, must use the same authenticated driver."""
    program = None
    count = 0
    for binary in BINARIES:
        for name, test in results.get(binary, {}).items():
            measured = [item for item in test["observations"] if item["kind"] in KINDS]
            if not measured:
                continue
            check(test.get("queryAssertions") is True, "analysis assertion was not executed")
            if measured[0]["kind"] in solver.KINDS:
                solver.trials(name, measured)
            elif "::proptests::" in name:
                same("complete analysis property", 256, len(measured))
            for item in measured:
                driver = item["evidence"]["trace"]["driver"]
                if program is None:
                    program = driver["program"]
                same("analysis driver identity", {"compiler": candidate, "sources": expected, "program": program}, driver)
                count += 1
    check(count, "missing analysis fixture comparisons")
    return count


def prepare(root, tools, corpus, target):
    """The executable receives only graphs, never test names, concrete witnesses or expected answers."""
    cases = [case for binary in BINARIES for _, group in sorted(corpus.get(binary, {}).items())
             for case in group if case["kind"] in KINDS]
    prepared = defaultdict(deque)
    if not cases:
        return prepared
    inputs = identity(root)
    lines = [frame(case) for case in cases]
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        built, _ = services.build(tools, Path(tmp) / "driver", sources(root), timeout=900)
        program = Path(built["program"])
        driver = {"sources": inputs, "compiler": compiler.file_digest(tools.candidate),
                  "program": compiler.file_digest(program)}
        result = subprocess.run([program], input=("\n".join(lines) + "\n").encode(), capture_output=True,
                                check=True, timeout=600)
        check(not result.stderr and driver["program"] == compiler.file_digest(program) and identity(root) == inputs,
              "analysis driver failed or changed")
    for case, output in zip(cases, result.stdout.splitlines(), strict=True):
        row = json.loads(output)
        kind = case["kind"]
        if kind in solver.RAW:
            key = "raw"
        elif kind in shapes.KINDS | solver.KINDS:
            key = "type"
        else:
            key = "graph" if kind == bounds.KIND else "definitions"
        check(key in row, f"invalid analysis fixture: {case['test']}")
        prepared[case["test"]].append({**row, "driver": driver})
    return prepared
