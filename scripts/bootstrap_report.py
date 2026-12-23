#!/usr/bin/env python3
"""Render a retained self-build comparison without executing a compiler."""

import argparse
from collections import Counter
from pathlib import Path

import bootstrap_cases as compiler_cases
import bootstrap_measure as measure
from bootstrap_native import check
import bootstrap_perceus as perceus
import bootstrap_qualification as qualification
import bootstrap_rebuild as rebuild
import bootstrap_receipts as receipts
import compiler


def results(root, profile):
    summary = qualification.read(root / "reports" / f"qualification-{profile}.json")
    report = qualification.read(root / "reports" / f"self-build-{profile}.json")
    check(summary["schemaVersion"] == report["schemaVersion"] == 1
          and set(summary["checks"]) == set(qualification.PARTS)
          and summary["rebuild"] == rebuild.digest(report)
          and summary["directory"] == report["directory"], "incomplete or stale comparison")
    run = root / "rebuilds" / report["directory"]
    check(run.parent == root / "rebuilds" and run == run.resolve(strict=True),
          "invalid retained directory")
    check(qualification.read(run / "rebuild.json") == report, "inconsistent generation report")
    records = {}
    for name, identity in summary["checks"].items():
        path = run / "qualification" / f"{name}.json"
        check(compiler.file_digest(path) == identity, f"{name}: evidence index changed")
        inputs = qualification.read(path)["inputs"]
        check(inputs["rebuild"] == summary["rebuild"], f"{name}: different compiler")
        records[name] = qualification.completed(path, name, inputs)
    generations = {}
    for key in ("one", "two", "three"):
        path = run / key / "generation.json"
        check(compiler.file_digest(path) == report["generations"][key]["report"],
              f"generation {key} changed")
        generations[key] = qualification.read(path)
    rebuild.same_build(generations["two"], generations["three"])
    return report, generations, records


def seconds(ns):
    return f"{ns / 1e9:,.3f}"


def mib(value):
    return f"{value / 2**20:,.1f}"


def grouped_results(suites):
    """Report complete phase libraries separately from selected integration tests."""
    groups = {"Compiler libraries": Counter(), "Driver selections": Counter(), "Integration tests": Counter()}
    check(set(suites) == compiler_cases.targets(), "incomplete compiler test selection")
    for name, counts in suites.items():
        key = "Compiler libraries" if name in compiler_cases.LIBRARIES else "Integration tests"
        if name == compiler_cases.cache.DRIVER:
            key = "Driver selections"
        groups[key].update(counts)
    return groups


def test_counts(name, counts):
    values = [counts.get(k, 0) for k in
              ("observed", "partial", "counterpart", "different", "unavailable", "worker", "unmapped")]
    check(sum(values) == sum(counts.values()), f"{name}: unknown test classification")
    print(f"| {name} | {sum(values):,} | " + " | ".join(f"{x:,}" for x in values) + " |")


def ownership_coverage(cases):
    """Keep executable comparisons distinct from names and reviewed exclusions."""
    inventory = cases["perceus"]
    totals = Counter(inventory["totals"])
    check(sum(totals.values()) == inventory["cases"], "inconsistent integration totals")
    print("\n### Ownership tests\n")
    print("These rows refer to tests counted above. Each row uses the original Rust assertions. "
          "A control changes only the compiler's treatment of permanent data.\n")
    print("| Target | Rust tests | Default passes | Pass with `no-static` |")
    print("|---|---:|---:|---:|")
    for name in perceus.CORE:
        row = Counter(inventory["targets"][name])
        passed = row["observed"] + row["image"]
        changed = row["different"] + row["image-difference"]
        check(passed + changed == sum(row.values()), "missing direct ownership assertions")
        print(f"| `{name}` | {sum(row.values())} | {passed} | {changed} |")
    print(f"\nLibtest listed {inventory['cases']:,} integration cases in {len(inventory['targets'])} targets. "
          f"The audit records {totals['excluded']} named exclusions, {totals['worker']} worker entries and "
          f"{totals['private']} additional private assertions with executed Fai counterparts. "
          "See `perceus/coverage.tsv` for each name, execution path and exclusion reason.")
    direct = cases["retained"]
    print(f"\nThe image comparison checked {direct['contracts']:,} inline contract invocations. "
          f"{len(direct['rssKiB'])} native process tests also recorded current and peak RSS "
          "before and after work. RSS and allocator counts have separate accounting domains.")


def render(report, generations, checks):
    second = generations["two"]
    print("## Compiler self-build\n")
    print(f"Source `{report['sourceRevision']}` · Seed `{report['seed']['pin']['revision']}` · "
          f"`{report['seed']['pin']['target']}`\n")
    print(f"Both isolated builds produced **{report['objects']:,} identical objects** "
          f"from {len(report['sources'])} compiler sources. "
          f"Link inputs: {len(second['output']['linkedInputs']):,}.\n")
    print(f"- Executable SHA-256: `{second['output']['executable']}`")
    print(f"- Typed and owned IR SHA-256: `{report['core']}`")
    print(f"- Independent ownership checks: {checks['ownership']['two']['blocks']:,} blocks "
          f"across {checks['ownership']['two']['definitions']:,} definitions per compiler.")
    generated = checks["suites"]["declarations"]["properties"]
    print(f"- Compiler tests: {checks['suites']['count']:,} cases with the seed and each generation, "
          f"including {len(generated):,} generated properties at 128 trials each.")
    discovery = checks["suites"]["discovery"]
    print(f"- Discovery agreed on every name and source location. "
          f"{discovery['smaller']:,} of {discovery['suites']:,} worker images shrank "
          f"({discovery['full']:,} to {discovery['projected']:,} units in total).")
    print("- The compiler rejected missing sources, modified standard sources and an intentional "
          "type error. Separate source changes altered one diagnostic and one generated operation.")
    cases = checks["cases"]
    print("\n### Rust test inputs and assertions\n")
    check(cases["counterparts"] == checks["suites"]["counterparts"], "different test correspondence")
    print(f"The {len(compiler_cases.LIBRARIES)} phase libraries include every unit test and property. "
          "Integration targets have their own selections. The separate retained-image and installed-client "
          "runs below share no test identities with this table.\n")
    print("| Suite | Total | Matching observations | Partial | Fai counterparts only | Differences | Unavailable inputs | Workers | Unmapped |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    for name, counts in grouped_results(cases["suites"]).items():
        test_counts(f"**{name} subtotal**", counts)
    for name, counts in sorted(cases["suites"].items()):
        test_counts(f"`{name}`", counts)
    print("\nPartial checks compare arity or representation and verify ownership and native emission, "
          "or check rejection of deliberately invalid backend inputs. The original Rust assertions "
          "can also require a particular optimization, instruction sequence or recovery node.")
    print("\nWorker entries run only under their parent tests. The evidence lists each verified "
          "parent and its input digest. The parent rows contain the observations.")
    properties = cases["properties"]
    print(f"\nThe table includes {properties['count']:,} Rust properties with seed {properties['seed']}. "
          f"{properties['recorded']:,} exported {properties['requests']:,} observation requests. "
          "Properties that manipulate private compiler data directly have named Fai counterparts.")
    print("\n### Original assertions evaluated with Fai answers\n")
    print("| Input to the Rust test | Passed | Different | Total |")
    print("|---|---:|---:|---:|")
    families = cases["queryFamilies"]
    for label, values in (
            ("Typed queries and IR predicates", families["queries"]),
            ("Solver operations, row evidence and literal decoding", families["solver"]),
            ("Bounds, ownership graphs and field classification", families["analysis"]),
            ("Warm and clean revisions", families["incremental"]),
            ("Live and retained storage", families["storage"]),
            ("Driver allocation, copy and view counters", families["counters"]),
            ("Code generator execution", cases["executionAssertions"]),
            ("Unmodified Cranelift text", cases["instructionAssertions"])):
        print(f"| {label} | {values.get('passed', 0):,} | {values.get('different', 0):,} | "
              f"{sum(values.values()):,} |")
    observations = cases["observations"]
    print(f"\nThe solver comparison checked {observations['typeEquation']:,} equations, "
          f"{observations['recordScheme']:,} record generalizations and {observations['rowOffsets']:,} "
          f"ordered offset lists. The literal comparison checked {observations['integerLiteral']:,} integers, "
          f"{observations['stringLiteral']:,} escaped strings and {observations['literalTermination']:,} "
          "decoder responses for arbitrary input.")
    print(f"\nThe analysis driver checked {observations['boundsProof']:,} bounds queries, "
          f"{observations['localAcquisitions']:,} local and {observations['programAcquisitions']:,} "
          "whole-program acquisition sequences. These are requests, including generated trials.")
    revisions = sum(n for key, n in observations.items() if key.endswith("Edits"))
    print(f"\nVerified {revisions:,} complete revisions and {observations['editedObjects']:,} "
          "native objects, counting each generated function's object separately. Repeated "
          "reads executed zero queries. Other assertions within a Rust test still run on Rust.")
    controls = ", ".join(f"`{mode}`: {count}" for mode, count in sorted(cases["controls"].items()))
    print(f"\nSuccessful source-identical controls ({controls}) are separate from the default "
          "outcomes above. `coverage.tsv` lists the checked facts and all differences.")
    verified = cases["differences"]
    check(sum(verified.values()) == sum(g.get("different", 0) for g in cases["suites"].values()),
          "unaccounted compiler differences")
    if verified:
        print("\nVerified causes of differing results: " +
              ", ".join(f"`{key}`: {n}" for key, n in sorted(verified.items())) + ".")
    bindings = cases["types"]
    print(f"\nOn the compiler's own source, {bindings['exactSignatures']:,} of "
          f"{bindings['definitions']:,} signatures matched after variable renaming, including "
          f"all {bindings['exported']:,} exported signatures. The comparison covered {bindings['binders']:,} "
          f"named binders. {bindings['exactBodies']:,} complete local environments matched. "
          "For each remaining signature or environment, applying one substitution to the more general "
          "Fai types reproduced the complete Rust result. `type-specializations.tsv` records each difference.")
    diagnostics = cases["diagnostics"]["results"]
    print(f"\nThe two public check commands agreed on {diagnostics['programs']:,} distinct file groups "
          f"from those tests ({diagnostics['accepted']:,} accepted, {diagnostics['rejected']:,} rejected). "
          "Both used ordinary user files and their full standard library. These observations do not "
          "add Rust test identities.")
    objects = cases["readers"]
    print(f"\n{objects['passed']:,} of {objects['count']:,} original symbol predicates passed on the "
          "complete emitted objects. "
          f"{objects['controls']:,} differing predicates passed with `no-tokens`. "
          "The report keeps all default differences, the exact failing assertions and the "
          "alternative calling and ownership conventions.")
    direct = cases["retained"]
    print(f"\nThe retained-image runner passed {direct['passed']:,} of {direct['count']:,} "
          f"additional Rust assertions, including {direct['properties']:,} property tests. "
          f"The {len(direct['differences'])} allocation differences passed with `no-static`. "
          f"These tests used {direct['exports']:,} exports across {direct['programs']:,} source/control groups. "
          "The original tests supplied arguments and checked returned values, ownership, "
           "storage, serialized worker instructions and linked executables.")
    driver = cases["driver"]
    ordinary, disabled, longer = driver["allocations"]
    print(f"\nThe driver controls checked {driver['profile']['objects']} cache entries with a different build "
          "identity. Two driver counterparts differ from Rust: a first-class comparison executes, and "
          "a permanent base record keeps the caller key stable. With `no-static` the original reuse edit "
          f"changes that key. A recursive builder allocated {ordinary} cells for 64 updates and {longer} "
          f"for 16,384; `no-tokens` required {disabled} for 64 updates.")
    clients = checks["clients"]
    check(clients["manifest"]["compiler"] == second["output"]["executable"],
          "integration tests ran against a different compiler")
    print(f"\nThe installed self-build passed {clients['count']:,} Rust CLI, editor and executable "
          f"tests across {len(clients['binaries'])} integration binaries.")
    ownership_coverage(cases)
    print("\n### Identical-source compiler controls\n")
    controls = checks["controls"]
    host = controls["host"]
    print(f"{host['cpu']} · {host['system']} · {len(host['affinity'])} logical CPUs available "
          f"· process limits `{host['limits']}`\n")
    print("Each compiler checked, lowered and encoded every compiler definition with ordinary "
          "settings. Elapsed time includes process startup and shutdown. Allocation counters and "
          "process peak RSS come from separate executions of the same objects with counters enabled. "
          "Single observations are descriptive. Negative deltas denote added cost in the default build.\n")
    print("| Compiler | Time (s) | Allocations | Δ vs default | Allocated MiB | Peak live MiB | "
          "Peak backing MiB | Retained slabs MiB | Peak RSS MiB |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    for name in measure.MODES:
        item = controls["modes"][name]
        storage = item["storage"]
        c = storage["counters"]
        delta = item.get("disabledMinusEnabled", {}).get("allocations", 0)
        print(f"| `{name}` | {seconds(item['time']['executionNs'])} | {c['allocations']:,} | "
              f"{delta:+,} | {mib(c['allocatedBytes'])} | {mib(c['peakLiveBytes'])} | "
              f"{mib(c['peakBackingBytes'])} | {mib(c['retainedSlabBytes'])} | "
              f"{mib(storage['peakRssKiB'] * 1024)} |")
    print("\n### Analysis costs\n")
    print("| Compiler | " + " | ".join(measure.PHASES) + " |")
    print("|---|" + "---:|" * len(measure.PHASES))
    for name in measure.MODES:
        phases = controls["modes"][name]["time"]["phases"]
        print(f"| `{name}` | " + " | ".join(f"{phases[p]['wallMs']:,} ms" for p in measure.PHASES) + " |")
    print("\n### Compiler edits\n")
    print("| Edit | Check (s) | Build after check (s) | Clean build (s) | Inference groups | "
          "Object cache misses |")
    print("|---|---:|---:|---:|---:|---:|")
    edits = checks["edits"]["observations"]
    for name in ("initial", "unchanged", "comment", "instruction", "error", "moved", "signature", "repaired"):
        item = edits[name]
        print(f"| {name} | {seconds(item['checkNs'])} | {seconds(item['buildAfterCheckNs'])} | "
              f"{seconds(item['coldBuildNs'])} | {item['checkWork']['inference']:,} | "
              f"{len(item['cacheMisses']):,} |")
    print("\n| Test revision | Session (s) | Clean test (s) | Inference groups | Outcome |")
    print("|---|---:|---:|---:|---|")
    for name in ("initial", "warm", "changed", "repair"):
        item = checks["tests"]["observations"][name]
        print(f"| {name} | {seconds(item['testNs'])} | {seconds(item['coldTestNs'])} | "
              f"{item['work']['inference']:,} | {item['result']['status']} |")
    print("\nThe changed test intentionally fails. Every revision agreed with a clean evaluation.\n")
    print("| Edits | Unrelated modules | Retained queries | Peak live MiB | Peak backing MiB | Peak RSS MiB |")
    print("|---:|---:|---:|---:|---:|---:|")
    for key in ("short", "long", "large"):
        item = checks["space"][key]
        c = item["storage"]
        print(f"| {item['edits']} | {item['unrelated']} | {item['retained']:,} | "
              f"{mib(c['peakLiveBytes'])} | {mib(c['peakBackingBytes'])} | "
              f"{mib(item['peakRssKiB'] * 1024)} |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, default=compiler.ROOT / "target/bootstrap")
    parser.add_argument("--profile", choices=compiler.PROFILES, default="ci")
    args = parser.parse_args()
    root = args.directory.resolve(strict=True)
    report, generations, checks = results(root, args.profile)
    rebuild.archived(root, report, generations, args.profile)
    receipts.verify_all(root / "rebuilds" / report["directory"] / "qualification", report, checks)
    render(report, generations, checks)
