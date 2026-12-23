"""Account for each Rust integration test exactly once, including worker-only entry points."""

from collections import Counter, defaultdict
import json
import os
import re
import shutil
import subprocess
import tempfile

import bootstrap_cases as cases
import bootstrap_history as history
from bootstrap_native import check
from bootstrap_observations import same
import bootstrap_readers as readers
import bootstrap_rebuild as rebuild
import bootstrap_retained as retained
import compiler


PREFIX = "fai-tests::"
LINKS = "perceus-counterparts.tsv"
REVIEW = "perceus-review.tsv"
TARGETS = ("retained_images", "integration_inventory")
CORE = ("owned_maps", "perceus_space", "perceus_storage", "reuse")


def sources(root):
    return {p.stem: compiler.file_digest(rebuild.regular(p))
            for p in sorted((root / "crates/fai-tests/tests").glob("*.rs"))}


def lines(path):
    return rebuild.regular(path).read_text(encoding="utf-8").splitlines()


def available(directory, modules, driver=()):
    """Read actual libtest names, including properties, macros and nested modules."""
    inventory = {}
    owners = {}
    remaining = set(driver)
    for target in TARGETS:
        rows = lines(directory / f"{target}.txt")
        for row in rows:
            name, sep, kind = row.rpartition(": ")
            module, _, leaf = name.partition("::")
            if name in remaining and target == "retained_images" and kind == "test":
                remaining.remove(name)
                continue
            check(sep and kind == "test" and module in modules and leaf and not re.search(r"\s", name),
                  f"unknown integration test: {row}")
            check(owners.setdefault(module, target) == target and name not in inventory,
                  f"duplicate integration target or test: {name}")
            inventory[name] = target
    same("integration target inventory", sorted(modules), sorted(owners))
    check(not remaining, f"missing driver build tests: {sorted(remaining)}")
    return inventory


def review(path, remaining):
    """Pin the name set in each reviewed exclusion, so a new test requires a decision."""
    grouped = defaultdict(list)
    for name in sorted(remaining):
        target, _, leaf = name.partition("::")
        grouped[target].append(leaf)
    header, *rows = lines(path)
    check(header == "Target\tCount\tNames SHA-256\tOutside the ownership comparison", "wrong review header")
    reasons = {}
    for line in rows:
        target, count, digest, reason = line.split("\t")
        check(target in grouped and target not in reasons and reason.strip(), "unrecognized review entry")
        names = grouped[target]
        same(f"{target}: unreviewed integration tests", [len(names), rebuild.digest(names)], [int(count), digest])
        reasons[target] = reason
    same("unreviewed integration targets", sorted(grouped), list(reasons))
    return reasons


def qualify_names(names):
    return {PREFIX + name for name in names}


def partition(inventory, rows, images, objects, clients, groups):
    """Names in several binaries can supply different evidence for a single test."""
    labels = {}

    def register(name, category):
        check(name in inventory and name not in labels, f"missing or duplicate test: {name}")
        labels[name] = category

    for key, state in rows.items():
        if key.startswith(PREFIX):
            check(state in {"observed", "different", "worker", "counterpart"}, f"incomplete test: {key}")
            register(key.removeprefix(PREFIX), state)
    for key in clients:
        if key.startswith(PREFIX):
            register(key.removeprefix(PREFIX), "installed")
    for name in images:
        register(name, "image-difference" if name in retained.STATIC else "image")
    for name in objects:
        register(name, "object-difference" if name in readers.TOKENS or name in readers.ALTERNATIVES else "object")
    for module, (child, _) in retained.WORKERS.items():
        register(f"{module}::{child}", "worker")
    different = qualify_names(set(retained.STATIC) | readers.TOKENS.keys() | readers.ALTERNATIVES.keys())
    check(different <= groups.keys(), f"missing Fai counterparts for {sorted(different - groups.keys())}")
    for name, spec in retained.STATIC.items():
        check(("NativeLiteralTests", spec[-1]) in groups[PREFIX + name], "wrong permanent-data counterpart")
    private = []
    for key in sorted(groups):
        name = key.removeprefix(PREFIX)
        check(name != key and name in inventory, f"unknown ownership test {key}")
        if name in labels:
            check(key in different or key in rows and labels[name] == "observed",
                  f"unexpected ownership correspondence: {name}")
        else:
            check(inventory[name] == "retained_images", f"missing private reference test {name}")
            register(name, "private")
            private.append(name)
    return labels, private


def index(directory, modules, rows, images, objects, clients):
    direct = retained.DRIVER_IMAGES.keys()
    private_driver = {n.removeprefix("fai-driver::") for n in rows if n.startswith("fai-driver::build_tests::")}
    check(private_driver and not direct & private_driver, "missing or duplicated driver build coverage")
    inventory = available(directory, modules, direct | private_driver)
    supported = sorted(n for n, target in inventory.items() if target == "retained_images")
    same("retained image tests", retained.image_tests([*supported, *direct]), images)
    images = [n for n in images if n not in direct]
    same("original object readers", readers.selected(supported, images), objects)
    groups = cases.counterparts(directory / LINKS)
    labels, private = partition(inventory, rows, images, objects, clients, groups)
    reasons = review(directory / REVIEW, inventory.keys() - labels.keys())
    output = ["Rust test\tEvidence\tFai cases or reason for exclusion"]
    counts = defaultdict(Counter)
    for name in sorted(inventory):
        target = name.partition("::")[0]
        category = labels.get(name, "excluded")
        counts[target][category] += 1
        key = PREFIX + name
        detail = "; ".join(f"{module}: {leaf}" for module, leaf in sorted(groups.get(key, ())))
        output.append(f"{key}\t{category}\t{detail or (reasons[target] if category == 'excluded' else '-')}")
    for target in CORE:
        check(counts[target] and not (counts[target].keys() - {"image", "image-difference", "observed", "different"}),
              f"{target}: incomplete direct replay")
    return "\n".join(output) + "\n", private, {k: dict(v) for k, v in counts.items()}


def verify(directory, inputs, rows, images, objects, clients, binary):
    sources_index = json.loads(rebuild.regular(directory / "sources.json").read_bytes())
    same("integration sources", inputs["integrationSources"], rebuild.digest(sources_index))
    for name, key in ((LINKS, "perceusLinks"), (REVIEW, "perceusReview")):
        same("integration review", inputs[key], compiler.file_digest(rebuild.regular(directory / name)))
    binaries = json.loads(rebuild.regular(directory / "binaries.json").read_bytes())
    check(set(binaries) == set(TARGETS) and binaries["retained_images"] == binary
          and all(map(history.digest, binaries.values())), "different integration binaries")
    text, private, counts = index(directory, sources_index, rows, images, objects, clients)
    check(text.encode() == rebuild.regular(directory / "coverage.tsv").read_bytes(), "integration evidence changed")
    raw = rebuild.regular(directory / "private.txt").read_bytes()
    observed = re.findall(rb"^test (\S+) \.\.\. (ok|FAILED|ignored)$", raw, re.M)
    same("original private Rust tests", [(name, "ok") for name in private],
         sorted((name.decode(), status.decode()) for name, status in observed))
    expected = f"test result: ok. {len(private)} passed; 0 failed; 0 ignored;".encode()
    check(private and raw.count(expected) == 1 and b"skipping:" not in raw, "incomplete private Rust run")
    totals = sum((Counter(v) for v in counts.values()), Counter())
    return {"targets": counts, "totals": dict(totals), "cases": sum(totals.values()),
            "correspondences": len(cases.counterparts(directory / LINKS)), "executables": binaries,
            "inventory": compiler.file_digest(directory / "coverage.tsv")}


def run(root, directory, binaries, rows, images, objects):
    directory.mkdir()
    modules = sources(root)
    rebuild.write(directory / "sources.json", modules)
    for name in (LINKS, REVIEW):
        shutil.copyfile(root / "bootstrap" / name, directory / name)
    identities = {}
    for target, binary in binaries.items():
        identities[target] = compiler.file_digest(binary)
        data = subprocess.check_output([binary, "--list", "--format=terse"], timeout=60)
        (directory / f"{target}.txt").write_bytes(data)
    rebuild.write(directory / "binaries.json", identities)
    clients = lines(root / "bootstrap/client-cases.txt")
    text, private, _ = index(directory, modules, rows, images, objects, clients)
    (directory / "coverage.tsv").write_text(text, encoding="utf-8")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("FAI_RETAINED_", "FAI_BOOTSTRAP_", "PROPTEST_"))}
    env.update(PROPTEST_RNG_SEED=retained.SEED, PROPTEST_DISABLE_FAILURE_PERSISTENCE="1", INSTA_UPDATE="no")
    with tempfile.TemporaryDirectory(dir=directory) as tmp:
        command = [binaries["retained_images"], "--exact", *private, "--test-threads=1", "--show-output"]
        result = subprocess.run(command, cwd=root / "crates/fai-tests", env={**env, "TMPDIR": tmp},
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=900)
    (directory / "private.txt").write_bytes(result.stdout)
    result.check_returncode()
    same("integration executables after replay", identities, {k: compiler.file_digest(p) for k, p in binaries.items()})
    return verify(directory, {"perceusLinks": compiler.file_digest(root / "bootstrap" / LINKS),
                              "perceusReview": compiler.file_digest(root / "bootstrap" / REVIEW),
                              "integrationSources": rebuild.digest(modules)}, rows, images, objects, clients,
                  identities["retained_images"])
