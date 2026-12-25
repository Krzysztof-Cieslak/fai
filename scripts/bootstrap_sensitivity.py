#!/usr/bin/env python3
"""Check that named Fai counterparts detect specific compiler implementation faults."""

import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import re
import shutil
import tempfile

import bootstrap_feedback as feedback
from bootstrap_native import check
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import bootstrap_services as services
from bootstrap_verify import source_contracts, suite_sites
import compiler


STAGES = ("original", "changed", "repeated", "restored")
OPTIONS = ["--deny-focused", "--seed", "42", "--trials", "128", "--size", "100",
           "--timeout-ms", "120000", "--discovery-ms", "300000"]

# These original properties need an implementation fault even when the
# compiler comparison recorded a matching public answer.
TYPE_PROPERTIES = {
    "prop_tests::unify_is_reflexive",
    "prop_tests::unify_is_symmetric",
    "prop_tests::unify_makes_sides_equal",
    "prop_tests::fresh_var_unifies_with_anything",
    "prop_tests::reify_is_stable",
    "prop_tests::render_is_stable",
    "prop_tests::record_reification_preserves_sharing_under_field_permutation",
    "evidence::proptests::requirements_are_complete_deduped_and_ordered",
}
LITERAL_PROPERTIES = {
    "proptests::decimal_literals_round_trip",
    "proptests::hex_literals_round_trip",
    "proptests::octal_and_binary_round_trip",
    "proptests::underscores_are_ignored",
    "proptests::string_literals_round_trip",
    "proptests::string_decoding_never_panics",
}


def is_property(name):
    return name.startswith("fai-tests::properties::") or "proptest" in name or "prop_test" in name


def counterparts(path):
    """Read the reviewed many-to-many links without loading either compiler."""
    header, *lines = rebuild.regular(path).read_text(encoding="utf-8").splitlines()
    check(header == "Rust test\tFai module\tCase" and lines, "invalid counterpart file")
    groups = defaultdict(set)
    for line in lines:
        rust, module, case = line.split("\t")
        check(rust.startswith("fai-") and "::" in rust and re.fullmatch("[A-Z][A-Za-z0-9]*", module)
              and case and (module, case) not in groups[rust], f"invalid counterpart: {line}")
        groups[rust].add((module, case))
    return groups


def inventory(path):
    header, *lines = rebuild.regular(path).read_text(encoding="utf-8").splitlines()
    check(header == "Rust test\tResult\tObservations" and lines, "invalid test inventory")
    entries = {}
    for line in lines:
        name, state, detail = line.split("\t")
        check(name not in entries and "::" in name, f"duplicate or invalid test: {name}")
        entries[name] = (state, detail)
    check(list(entries) == sorted(entries), "unordered test inventory")
    return entries


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    return json.loads(rebuild.regular(path).read_bytes())


def required(root):
    """Include every link of a difference, private case or ownership integration."""
    folder = root / "bootstrap"
    links = counterparts(folder / "counterparts.tsv")
    ownership = counterparts(folder / "perceus-counterparts.tsv")
    entries = inventory(folder / "test-coverage.tsv")
    for name, tests in links.items():
        modules = ",".join(sorted({module for module, _ in tests}))
        check(name in entries and entries[name][1].partition("Fai:")[2] == modules,
              f"counterpart modules disagree with the inventory: {name}")
    targets = defaultdict(list)
    for name, (state, _) in entries.items():
        check(state in ("observed", "different", "counterpart", "worker"), f"incomplete comparison: {name}")
        binary, test = name.split("::", 1)
        generated = ((binary == "fai-types" and (test in TYPE_PROPERTIES or test.startswith("evidence::tests::")))
                     or (binary == "fai-core" and test in LITERAL_PROPERTIES))
        if state in ("different", "counterpart") or generated:
            check(links.get(name), f"missing counterpart: {name}")
            for key in links[name]:
                targets[key].append(name)
    for name, group in ownership.items():
        # An edit history can have both a direct observation and a private
        # worker assertion. Only the latter belongs in this selection.
        check(name not in entries or entries[name][0] == "observed", "overlapping private cases")
        for key in group:
            targets[key].append(name)
    return {key: sorted(names) for key, names in targets.items()}


def declarations(root):
    result = {}
    for source in sorted((root / "compiler/tests").glob("*.fai")):
        for (number, _), (kind, literal) in suite_sites(source).items():
            key = source.stem, json.loads(literal)
            check(key not in result, f"ambiguous declaration: {key}")
            result[key] = {"line": number, "kind": kind}
    return result


def change(raw, before, after):
    check(isinstance(before, str) and isinstance(after, str) and before and before != after
          and raw.count(before.encode()) == 1, f"expected exactly one site for {before!r}")
    return raw.replace(before.encode(), after.encode())


def probes(root, edits, targets, sites):
    sources = {p.stem: p for p in services.compiler_files(root)}
    selected = {}
    for edit in edits:
        check(set(edit) == {"module", "before", "after", "fault", "tests"} and edit["fault"].strip()
              and edit["module"] in sources and edit["tests"], "invalid implementation edit")
        path = sources[edit["module"]]
        raw = path.read_bytes()
        changed = change(raw, edit["before"], edit["after"])
        details = {key: edit[key] for key in ("fault", "before", "after")}
        details.update(path=path.relative_to(root / "compiler").as_posix(),
                       original=sha(raw), changed=sha(changed))
        for module, titles in edit["tests"].items():
            check(isinstance(titles, list) and titles, "missing probe names")
            for title in titles:
                key = module, title
                check(key in sites and key not in selected, f"missing or repeated probe: {key}")
                check(key in targets, f"no matching Rust test: {key}")
                if any(map(is_property, targets[key])):
                    check(sites[key]["kind"] == "property", f"expected a generated probe: {key}")
                selected[key] = {**sites[key], "module": module, "title": title,
                                 "edit": details, "rust": targets[key]}
    check(targets.keys() == selected.keys(), f"missing probes: {sorted(targets.keys() - selected.keys())[:5]}")
    return sorted(selected.values(), key=lambda item: (item["module"], item["line"]))


def catalogue(root):
    files = sorted((root / "bootstrap/faults").glob("*.json"))
    edits = [item for path in files for item in read(path)]
    return probes(root, edits, required(root), declarations(root))


def test_sources(root, module):
    """Include helper suites but run only the requested leaf."""
    files = {f.stem: f for f in (root / "compiler/tests").glob("*.fai")}
    selected = set()
    pending = [module]
    while pending:
        current = pending.pop()
        if current not in selected:
            selected.add(current)
            refs = re.findall(r"\b([A-Z]\w*)\.", files[current].read_text(encoding="utf-8"))
            pending.extend(key for key in refs if key in files)
    return [files[key] for key in sorted(selected)]


def test_inputs(root, selection):
    """A file-list session filters every other leaf, including inline contracts in compiler dependencies."""
    inline = sum(1 for _ in source_contracts(root / "compiler/src"))
    counts = Counter(module for module, _ in declarations(root))
    counts.update(path.stem for path, _, _ in source_contracts(root / "compiler/tests"))
    groups = {}
    for module in sorted({probe["module"] for probe in selection}):
        files = test_sources(root, module)
        groups[module] = files, inline + sum(counts[path.stem] for path in files) - 1
    return groups


def source_map(tools, project, work):
    """Resolve the expression keys in a fresh, unchanged workspace with no selected suites."""
    frame = ["fai-workspace-1", "tests", ""]
    paths = {}
    with services.session(lambda _, mode, path: tools("workspace", mode, path), work) as process:
        ready, _ = services.exchange(process, "cancel", [])
        check(ready["ok"], "could not initialize test locations")
        for source in sorted(project.rglob("*.fai")):
            name = source.relative_to(project).as_posix()
            key = sha(name.encode())
            paths[key] = name
            (work / f"{key}.fai").write_bytes(source.read_bytes())
            frame.extend(["source", key, "read", "", "", "dependency"])
        for argument in ["--list", *OPTIONS]:
            frame.extend(["argument", argument])
        (work / "request").write_bytes("\0".join([*frame, "end"]).encode())
        reply, _ = services.exchange(process, "request", [], timeout=600, limit=64 << 20)
    check(reply["ok"] and reply["compilation"]["ok"] and not reply["results"] and reply["locations"],
          "could not resolve unedited test and assertion sites")
    return {key: [paths[path], span] for key, (path, span) in reply["locations"].items()}


def locations(root, table):
    """Check byte ranges against the actual test sources, including unselected declarations."""
    texts = {f"tests/{path.name}": path.read_bytes() for path in (root / "compiler/tests").glob("*.fai")}
    # The test files use simple top-level bindings, one unindented `let` per definition.
    bindings = {path: [(match.start(), match[1].decode()) for match in re.finditer(rb"(?m)^let +(\w+)\b", text)]
                for path, text in texts.items()}
    remaining = {(module, item["line"]): item["kind"] for (module, _), item in declarations(root).items()}
    result, seen = {}, set()
    for key, (path, span) in table.items():
        module = Path(path).stem
        check(path in texts and re.fullmatch(re.escape(module) + r"\.\w+:\d+", key),
              "test location outside its module")
        raw = texts[path]
        start, end = span
        check(type(start) is int and type(end) is int and 0 <= start < end <= len(raw)
              and (path, start) not in seen, "invalid or duplicate test location")
        seen.add((path, start))
        index = bisect_right(bindings[path], start, key=lambda item: item[0])
        check(index and key.startswith(f"{module}.{bindings[path][index - 1][1]}:"),
              "location belongs to another test binding")
        name = raw[start:end].decode()
        line = raw.count(b"\n", 0, start) + 1
        if name in ("Test.test", "Test.property"):
            check(key.startswith(module + ".tests:") and not raw[raw.rfind(b"\n", 0, start) + 1:start].strip()
                  and remaining.pop((module, line), None) == name[5:], "different test declaration")
        else:
            check(name in ("Test.describe", "Expect.isTrue", "Expect.fail", "Expect.equal"),
                  f"unexpected test operation at {key}")
        result[key] = {"path": path, "line": line, "span": span, "name": name}
    check(not remaining, "missing test locations")
    return result


def assertion_sites(probe, history, sites):
    result = history["changed"]["result"]
    check(result["source"] in sites, "missing test site")
    site = sites[result["source"]]
    start, end = result["span"]
    check(site["path"] == result["path"] and site["name"] == "Test." + probe["kind"]
          and site["line"] == probe["line"] and 0 <= start <= site["span"][0] < site["span"][1] <= end,
          "fault reached a different test site")
    failures = []
    for issue in result["failures"]:
        check(issue["source"] in sites, "missing assertion site")
        location = sites[issue["source"]]
        operation = location["name"]
        check((operation == "Expect.isTrue" and issue["expected"] == "true" and issue["actual"] == "false")
              or (operation == "Expect.equal" and issue["message"] == "values are not equal")
              or (operation == "Expect.fail" and issue["expected"] == issue["actual"] == ""),
              "failure does not match the assertion at its source location")
        failures.append(location)
    return {"test": site, "assertions": failures}


def check_case(probe, result, passed):
    module, title = probe["module"], probe["title"]
    path = result["names"]
    identity = "".join(f"{len(piece)}:{piece}" for piece in path)
    check(path and path[-1] == result["name"] == title and result["suite"] == module
          and result["id"] == result["identity"] == identity and result["kind"] == "case"
          and result["subject"] == module + ".tests" and re.fullmatch(re.escape(module) + r"\.tests:\d+", result["source"])
          and result["path"] == f"tests/{module}.fai", f"wrong test for {title}")
    check(result["termination"] is None and not result["stdout"], f"worker interruption or output: {title}")
    if passed:
        check(result["status"] == "passed" and not result["code"] and not result["failures"]
              and not result["message"], f"failed baseline or repair: {title}")
    else:
        check(result["status"] == "failed" and result["code"] == "FAI6009" and result["message"]
              and result["failures"] and all(x["kind"] == "assertion" for x in result["failures"]),
              f"expected an assertion failure: {title}")
        if probe["kind"] == "property":
            context = result["failures"][0]["context"]
            check(context.count("seed: 42; trials: 128; max size: 100") == 1
                  and sum(bool(re.fullmatch(r"counterexample: .+", item, re.S)) for item in context) == 1,
                  f"missing property witness: {title}")
        details = []
        for issue in result["failures"]:
            check(isinstance(issue["context"], list) and all(isinstance(x, str) for x in issue["context"])
                  and isinstance(issue["source"], str) and re.fullmatch(r"\w+\.\w+:\d+", issue["source"])
                  and all(isinstance(issue[k], str) for k in ("message", "expected", "actual")),
                  "missing structured assertion")
            details.append(f"assertion: {issue['message']}\nexpected: {issue['expected']}\n"
                           f"actual: {issue['actual']}\n" + "\n".join(issue["context"]))
        check(result["message"] == "\n".join(details), "failure text differs from the recorded assertions")


def verify(probe, evidence, filtered):
    """A compilation failure, worker crash or stale success cannot satisfy a probe."""
    check(set(evidence) == set(STAGES), "incomplete edit history")
    for stage in STAGES:
        item = evidence[stage]
        passed = stage in ("original", "restored")
        check(item["source"] == probe["edit"]["original" if passed else "changed"],
              "wrong source at edit boundary")
        check(item["filtered"] == filtered and item["options"] == [42, 128, 100] and item["focused"] is False,
              "case selection or generator settings changed")
        check(re.fullmatch(r"[0-9a-f]{64}", item["semantics"]) and
              item["discovery"].get(probe["module"] + ".tests", 0) > 0, "missing compiler observations")
        check_case(probe, item["result"], passed)
        work = item["work"]
        check(all(type(work[k]) is int and work[k] >= 0 for k in
                  ("executions", "inference", "edges", "evictions", "retained")), "invalid query counts")
        check(work["evictions"] == 0 and 0 < work["retained"] <= 196_608, "evicting query session")
        if stage == "repeated":
            check(work["executions"] == work["inference"] == work["edges"] == 0, "repeated fault recomputed")
            check(work["retained"] == evidence["changed"]["work"]["retained"], "warm query count changed")
        if stage in ("changed", "restored"):
            check(work["executions"] >= work["inference"] > 0, "edit did not reach inference")
    for first, second in (("original", "restored"), ("changed", "repeated")):
        a, b = evidence[first], evidence[second]
        check({**a, "work": b["work"]} == b, "replay or repair changed the observed result")
    for key in ("source", "id", "span", "names", "ordinal", "symbol", "binders"):
        check(evidence["original"]["result"][key] == evidence["changed"]["result"][key],
              "fault selected a different declaration")


def observe(session, files, project, probe, source):
    args = ["--filter", probe["title"], *OPTIONS, *files]
    row, _ = services.exchange(session, "test", args, timeout=900, limit=128 << 20)
    services.worker(row)
    typed = row["compilation"]
    check(typed["ok"] and not typed["diagnostics"] and not typed["warnings"],
          f"invalid compiler source: {(typed['diagnostics'] or typed['warnings'])[:2]}")
    [result] = row["results"]
    result["path"] = Path(result["path"]).relative_to(project).as_posix()
    counters = {k: typed["work"][k] for k in ("executions", "inference", "edges", "evictions")}
    return {"source": sha(source), "result": result, "filtered": row["filtered"], "focused": row["focused"],
            "options": [row["seed"], row["trials"], row["maxSize"]],
            "work": {**counters, "retained": typed["retained"]},
            "semantics": rebuild.digest(services.semantic(typed)), "discovery": row["discoveryUnits"]}


def exercise(session, files, project, probe):
    edit = probe["edit"]
    path = project / edit["path"]
    original = rebuild.regular(path).read_bytes()
    changed = change(original, edit["before"], edit["after"])
    history = {}
    try:
        for stage, source in zip(STAGES, (original, changed, changed, original), strict=True):
            if stage in ("changed", "restored"):
                path.write_bytes(source)
            check(path.read_bytes() == source, "wrong compiler input")
            history[stage] = observe(session, files, project, probe, source)
    finally:
        if path.read_bytes() != original:
            path.write_bytes(original)
    return history


def manifest(root, kit, selection):
    revision = portable.source_revision(root)
    tools, installation = feedback.kit_tools(kit, root)
    record = {"revision": revision, "kit": installation, "identity": tools.identity,
              "runner": compiler.file_digest(Path(__file__)), "options": OPTIONS, "tests": selection,
              "inputs": {part: rebuild.inventory(root / "compiler" / part) for part in ("src", "tests")}}
    check(installation["compiler"] == compiler.file_digest(tools.candidate), "compiler changed")
    return record, tools


def execute(root, kit, output, verify_only):
    selection = catalogue(root)
    inputs, tools = manifest(root, kit, selection)
    check(selection, "empty sensitivity selection")
    tests = test_inputs(root, selection)
    if not verify_only:
        output.mkdir(parents=True)
        rebuild.write(output / "inputs.json", inputs)
        with tempfile.TemporaryDirectory(dir=output) as scratch:
            copied = Path(scratch)
            project = copied / "compiler"
            for part in inputs["inputs"]:
                shutil.copytree(root / "compiler" / part, project / part)
            files = services.compiler_files(copied)
            table = source_map(tools, project, copied / "locations")
            sites = locations(root, table)
            rebuild.write(output / "locations.json", table)
            with services.session(tools, copied / "work") as session:
                for index, probe in enumerate(selection):
                    module = probe["module"]
                    sources, filtered = tests[module]
                    group = [project / "tests" / f.name for f in sources]
                    observed = exercise(session, [*group, *files], project, probe)
                    rebuild.write(output / f"{index:04}.json", {"probe": probe, "history": observed})
                    verify(probe, observed, filtered)
                    assertion_sites(probe, observed, sites)
                    print(f"{index+1}/{len(selection)} {module}: {probe['title']}", flush=True)
            check(all(rebuild.inventory(project / part) == digest for part, digest in inputs["inputs"].items()),
                  "probe left edits in the scratch compiler")
        check(manifest(root, kit, catalogue(root))[0] == inputs, "checkout or tools changed")
    check(read(output / "inputs.json") == inputs, "different compiler, tests or implementation edits")
    table = read(output / "locations.json")
    sites = locations(root, table)
    files, links = {}, {}
    for index, probe in enumerate(selection):
        path = output / f"{index:04}.json"
        item = read(path)
        check(item["probe"] == probe, "different probe order")
        _, filtered = tests[probe["module"]]
        verify(probe, item["history"], filtered)
        links[path.name] = assertion_sites(probe, item["history"], sites)
        files[path.name] = compiler.file_digest(path)
    summary = {"inputs": rebuild.digest(inputs), "locations": rebuild.digest(table), "sites": links,
               "results": files, **totals(selection)}
    if not verify_only:
        rebuild.write(output / "summary.json", summary)
    check(read(output / "summary.json") == summary and
          {p.name for p in output.iterdir()} == files.keys() | {"inputs.json", "locations.json", "summary.json"},
          "unexpected or changed probe evidence")
    print(f"Verified {rebuild.digest(summary)}")


def totals(selection):
    return {"tests": len(selection), "properties": sum(p["kind"] == "property" for p in selection),
            "faults": len({p["edit"]["changed"] for p in selection}),
            "rust": len({name for p in selection for name in p["rust"]})}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kit", type=Path, help="relocated Linux candidate from native qualification")
    parser.add_argument("--output", type=Path, help="new evidence directory, or existing one for --verify")
    parser.add_argument("--verify", action="store_true", help="reopen a completed comparison")
    opts = parser.parse_args()
    print(json.dumps(totals(catalogue(compiler.ROOT)), sort_keys=True), flush=True)
    if opts.kit or opts.output or opts.verify:
        if not opts.kit or not opts.output:
            parser.error("execution and verification require --kit and --output")
        execute(compiler.ROOT, opts.kit.resolve(strict=True), opts.output.resolve(), opts.verify)
