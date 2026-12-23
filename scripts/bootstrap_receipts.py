"""Recheck the Rust and Fai test evidence in a relocated archive without running it."""

import hashlib
import json
import re

import bootstrap_cases as cases
import bootstrap_cli_cases as clients
import bootstrap_diagnostics as diagnostics
import bootstrap_differences as differences
from bootstrap_native import check
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import bootstrap_retained as retained
import bootstrap_services as services
import bootstrap_types as types
import bootstrap_verify as verify
import compiler


def read(path):
    return json.loads(rebuild.regular(path).read_bytes())


def outcomes(folder, expected):
    text = rebuild.regular(folder / "stdout").read_text(encoding="utf-8")
    rows = re.findall(r"^test (\S+) \.\.\. (ok|FAILED)$", text, re.M)
    same("libtest identities", sorted(expected), sorted(name for name, _ in rows))
    same("libtest outcomes", expected, {name: result == "ok" for name, result in rows})


def queries(directory, binary, group, results):
    selected = {test: entry["queryAssertions"] for test, entry in results.items()
                if "queryAssertions" in entry}
    if not selected:
        return
    folder = directory / f"{binary}-assertions"
    outcomes(folder, selected)
    answers = read(directory / f"{binary}-queries.json")
    same("replayed query identities", sorted(selected), sorted(answers))
    receipts = cases.read_cases(folder, binary, selected, receipts=True)
    for test, passed in selected.items():
        supplied = cases.query_replies(group[test], results[test])
        same("measured query answers", supplied, answers[test])
        cases.verify_queries(test, group[test], receipts[test], supplied, passed)


def native_answers(inputs, observed, instructions):
    values = {}
    for case, item in zip(inputs, observed, strict=True):
        if case["kind"] != ("instructions" if instructions else "execute"):
            continue
        evidence = item["evidence"]
        source = dict(case["files"])[case["focus"]]
        if instructions:
            check(not values, "multiple instruction receipts for one test")
            _, shadow, concurrent = case["expected"]
            values = {"name": case["name"], "source": source, "shadow": shadow,
                      "concurrent": concurrent, "ir": evidence["ir"]}
        else:
            actual = evidence["execution"]
            same("native output", case["expected"][:2], actual[:2])
            check(len(actual) == 5 and all(type(n) is int and n >= 0 for n in actual[2:]),
                  "missing allocation observations")
            same("repeated execution", values.setdefault(source, actual), actual)
    check(values, "empty native replay")
    return values


def native(directory, group, results, *, instructions):
    key = "instructionAssertions" if instructions else "originalAssertions"
    selected = {test: item[key] for test, item in results.items() if key in item}
    folder = directory / ("replayed-instructions" if instructions else "replayed-assertions")
    outcomes(folder, selected)
    answers = read(directory / ("instructions.json" if instructions else "executions.json"))
    check(selected and sorted(selected) == sorted(answers), "different native replay requests")
    receipts = cases.read_cases(folder, "fai-codegen", selected, receipts=True)
    for test, passed in selected.items():
        supplied = native_answers(group[test], results[test]["observations"], instructions)
        same("measured native answers", supplied, answers[test])
        cases.verify_replay(test, group[test], receipts[test], supplied, instructions, passed)


def comparisons(directory, summary, inputs, expected_cases, *, properties=None):
    reference = directory / "reference"
    corpus = read(reference / "cases.json")
    same("compiler test targets", sorted(cases.targets()), sorted(corpus))
    results = read(directory / "results.json")
    mapping = directory / "counterparts.tsv"
    check(compiler.file_digest(mapping) == inputs["counterparts"], "test correspondence changed")
    groups = cases.counterparts(mapping)
    cases.verify_counterparts(groups, expected_cases, properties=properties)
    rows, observed = cases.summarize(corpus, results, groups)
    failures = read(directory / "failure-sites.json")
    sources = failures["sources"]
    check(rebuild.digest(sources) == inputs["assertionSources"], "Rust assertion sources changed")
    same("Rust failure sites", differences.failure_sites(directory, results, sources), failures["sites"])
    separate = {"compiler", "reference", "retained", "diagnostics", "types"}
    same("compiler case observations", observed, {k: v for k, v in summary.items() if k not in separate})
    programs = diagnostics.selection(corpus)
    events = diagnostics.read_events(directory / "diagnostics.jsonl")
    public = summary["diagnostics"]
    verified = diagnostics.verified(programs, events, public["standard"])
    same("public diagnostic comparisons", public["results"], verified)
    same("standard sources with diagnostics", sorted(public["standard"]), verified["standard"])
    check(summary["reference"].keys() == corpus.keys(), "incomplete Rust binary selection")
    cases.compare_inventory(directory / "coverage.tsv", rows)
    check(compiler.file_digest(directory / "coverage.tsv") == inputs["inventory"], "coverage differs")
    for name, group in corpus.items():
        check(re.fullmatch(r"fai-[a-z]+(?:::[a-z_]+)?", name), "unexpected Rust binary name")
        folder = reference / name.replace("::", "-")
        outcomes(folder, dict.fromkeys(group, True))
        same("Rust test observations", group, cases.read_cases(folder, name, group))
        queries(directory, name, group, results[name])
    for instructions in (False, True):
        native(directory, corpus["fai-codegen"], results["fai-codegen"], instructions=instructions)
    for mode, subset in cases.selections(corpus):
        folder = directory / mode
        control = cases.control_results(mode, subset, results)
        same("recorded control observations", control, read(folder / "results.json"))
        for name, group in subset.items():
            if name == "fai-codegen":
                native(folder, group, control[name], instructions=mode == "no-tokens")
            else:
                queries(folder, name, group, control[name])
    return set(rows)


def installed(directory, summary, inputs):
    manifest = summary["manifest"]
    check(summary["compiler"]["toolBuildId"] == hashlib.sha256(rebuild.canonical(manifest) + b"\n").hexdigest()
          and summary["compiler"]["sourceId"] == manifest["sources"],
          "incorrect installed tool identity")
    inventory = []
    for group, record in summary["binaries"].items():
        check(re.fullmatch(r"fai-(?:cli|tests|lsp)::[a-z0-9_]+", group), "invalid integration binary name")
        folder = directory / group.replace("::", "-")
        results = read(folder / "cases.json")
        check(rebuild.digest(results) == record["results"] and len(results) == record["count"] > 0,
              "client test summary changed")
        for index, (name, entry) in enumerate(sorted(results.items())):
            check(entry["log"] == f"{index:03}.txt", "unexpected integration test log")
            raw = rebuild.regular(folder / entry["log"]).read_bytes()
            check(hashlib.sha256(raw).hexdigest() == entry["sha256"] and
                  raw.count(clients.MARKER) == entry["receipts"] and entry["passed"] is True
                  and clients.passed(group, name, entry["status"], raw), f"unverified client case {name}")
            inventory.append(f"{group}::{name}")
    names = sorted(inventory)
    path = directory / "clients.txt"
    check(compiler.file_digest(path) == inputs["inventory"] and names == path.read_text().splitlines()
          and rebuild.digest(names) == summary["cases"] and len(names) == summary["count"] > 0,
          "client identity inventory differs")
    return names


def independent_tests(compiler_tests, image_tests, client_tests):
    """One Rust identity can contribute several facts but belongs to only one inventory."""
    all_names = set(compiler_tests)
    for label, names in (("retained image", image_tests), ("installed client", client_tests)):
        for name in names:
            check(name not in all_names, f"duplicate {label} test: {name}")
            all_names.add(name)


def suites(directory, summary):
    path = directory / "seed.json"
    check(compiler.file_digest(path) == summary["seedReport"], "seed report changed")
    reference = read(path)
    expected = verify.check_seed_reports(directory / "compiler", directory, reference)
    declarations = verify.suite_declarations(directory / "compiler", reference)
    same("compiler test declarations", summary["declarations"], declarations)
    check(len(expected) == summary["count"] and rebuild.digest(sorted(expected)) == summary["identities"],
          "compiler suite identities differ")
    check(rebuild.inventory(directory / "compiler") == summary["inputs"], "compiler test sources changed")
    for key in ("one", "two", "three"):
        check(not rebuild.regular(directory / f"{key}.stderr").read_bytes(), "unexpected compiler suite stderr")
        report = read(directory / f"{key}.json")
        verify.candidate_cases(report, expected)
        verify.suite_order(reference, report)
        same("compiler test results", summary["candidates"][key],
              {"results": rebuild.digest(report["results"]),
               "units": rebuild.digest(report["discoveryUnits"]),
               "semantics": rebuild.digest(services.semantic(report["compilation"]))})
        same("compiler generation tests", summary["candidates"]["one"], summary["candidates"][key])
    check(not rebuild.regular(directory / "listing.stderr").read_bytes(), "unexpected listing stderr")
    listed = verify.discovery_control(read(directory / "two.json"), read(directory / "listing.json"))
    same("compiler discovery control", summary["discovery"], listed)
    return expected


def verify_all(directory, report, summaries):
    """Bind the three inventories to the verified builds and to each other."""
    indices = {part: read(directory / f"{part}.json") for part in ("cases", "suites", "clients")}
    folders = {part: directory / index["directory"] / "observations" for part, index in indices.items()}
    expected = suites(folders["suites"], summaries["suites"])
    check(indices["suites"]["inputs"]["counterparts"] == indices["cases"]["inputs"]["counterparts"],
          "different compiler test mappings")
    generations = report["generations"]
    check(summaries["cases"]["compiler"] == generations["two"]["executable"]
          and summaries["cases"]["retained"]["compiler"] == generations["two"]["executable"]
          and summaries["clients"]["manifest"]["compiler"] == generations["three"]["executable"],
          "comparison used another compiler")
    compiler_tests = comparisons(folders["cases"], summaries["cases"], indices["cases"]["inputs"], expected,
                                 properties=summaries["suites"]["declarations"]["properties"])
    manifest = directory.parent.parent.parent / "sdk" / report["sdk"] / "manifest.json"
    check(compiler.file_digest(rebuild.regular(manifest)) == report["sdk"], "retained image SDK changed")
    sdk = read(manifest)
    bindings = types.verify(folders["cases"] / "types", sdk["compiler"], report["sources"],
                            indices["cases"]["inputs"]["specializations"])
    same("compiler definition and local observations", summaries["cases"]["types"], bindings)
    diagnostics.identity(summaries["cases"]["diagnostics"], sdk["compiler"], report["sources"],
                         generations["two"]["executable"], report["adapter"], report["sdk"])
    diagnostics.validate_sources(summaries["cases"]["diagnostics"]["standard"], retained.standard(sdk))
    checked = retained.verify(folders["cases"] / "retained", retained.standard(sdk),
                              indices["cases"]["inputs"]["retained"])
    same("retained integration assertions", summaries["cases"]["retained"], checked)
    same("retained differences", sorted(retained.STATIC), checked["differences"])
    cases.verify_counterparts({name: {("NativeLiteralTests", data[-1])}
                               for name, data in retained.STATIC.items()}, expected)
    client_tests = installed(folders["clients"], summaries["clients"], indices["clients"]["inputs"])
    image_tests = (folders["cases"] / "retained/cases.txt").read_text(encoding="utf-8").splitlines()
    independent_tests(compiler_tests, image_tests, client_tests)
