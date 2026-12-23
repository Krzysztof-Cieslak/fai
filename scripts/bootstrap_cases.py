"""Run Rust compiler tests, export their checked observations, and replay them in Fai."""

from collections import Counter, defaultdict
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

from bootstrap_native import check
import bootstrap_analysis as analysis
import bootstrap_bridges as bridges
import bootstrap_cache as cache
import bootstrap_corpus
import bootstrap_differences as differences
import bootstrap_history as history
import bootstrap_intrinsics as intrinsics
import bootstrap_layouts as layouts
import bootstrap_mutual as mutual
import bootstrap_observations as observations
import bootstrap_origins as origins
from bootstrap_observations import Difference, same
import bootstrap_rebuild as rebuild
import bootstrap_rejections as rejections
import bootstrap_scalar as scalar
import bootstrap_services as services
import bootstrap_space as space
import bootstrap_tail as tail
import compiler


LIBRARIES = ("fai-db", "fai-syntax", "fai-fmt", "fai-resolve", "fai-types", "fai-core", "fai-rc",
             "fai-codegen", "fai-contracts")
OWNERSHIP_QUERIES = {
    "borrowed_result_inputs": {"the_array_controls_lend_one_parameter_and_consume_the_other": ["borrow", "borrow"]},
    "hash_update": {"update_has_one_hash_and_one_probe_load_per_step": ["hashUpdate", "hashProbe"],
                    "updater_requires_a_pure_arrow": ["check"]},
    "http_headers": {"selective_reads_borrow_headers_and_bulk_enumeration_can_consume_them": ["borrow", "borrow"]},
    "ordered_arrays": {"complete_builder_retains_its_result_length_fact": ["builderLength"],
                       "filtering_builder_does_not_claim_the_input_length": ["builderLength"]},
    "permuted_operands": {"indexing_loop_borrows_its_invariant_owner": ["invariantLoan"]},
    "result_callbacks": {"a_consumed_callback_stays_on_the_stack_before_a_recursive_step": ["stackCallback"],
                         "a_partial_in_the_stopping_branch_stays_on_the_stack": ["stackCallback"]},
    "string_indices": {"first_class_byte_slice_keeps_the_callers_transferred_owner": ["borrow", "consumingSlice"],
                       "byte_slicing_borrows_the_buffer_through_a_forwarding_module": ["borrow"]},
}
SUITES = {"fai-syntax": ("imports",), "fai-fmt": ("format",),
          "fai-tests": ("local_inference", "real_world_locals", "cross_module", "fixtures",
                        "real_world", *history.SUITES, "perf_guards", "perceus_space", "perceus_storage",
                        "persistent_cache", "properties", *sorted(OWNERSHIP_QUERIES.keys() - history.SUITES.keys()))}
SYNTAX = {"syntax", "format"}
INTERNAL = {"fai-db", "fai-fmt", "fai-contracts", "fai-tests::perf_guards", cache.DRIVER}
TESTS = ("--skip", "proptest", "--skip", "prop_test")
TYPE_PROPERTIES = "fai-tests::properties"
PROPERTY_GROUPS = frozenset(LIBRARIES) | {"fai-syntax::imports", "fai-fmt::format", "fai-tests::reuse",
                                        TYPE_PROPERTIES}
PROPERTY_SEED = 42
# These helpers supply the source for a more specific assertion in the Rust
# caller. Passing an arity or an ABI comparison alone cannot establish it.
PARTIAL = {"lower", "rc", "instructions", "abi", "rejection"}
REPLAYS = {"execution": "FAI_BOOTSTRAP_REPLAY", "instructions": "FAI_BOOTSTRAP_REPLAY_IR",
           "queries": "FAI_BOOTSTRAP_REPLAY_QUERIES"}
# Keep the ordinary result even when a source-identical control explains it.
# Each control must reach and pass the original assertion independently.
CONTROLS = {
    "no-static": {
        "fai-codegen": ("reuse_tests::record_update_copies_when_shared",
                        "tests::record_update_copies_a_shared_record"),
        "fai-tests::reuse": ("record_update_shared_copies_once",
                             "reuse_skips_a_differently_sized_prefix_constructor"),
        "fai-tests::perceus_space": ("repeated_chunk_folds_keep_constant_storage",),
    },
    "no-tokens": {
        "fai-codegen": ("tests::concurrent_three_field_construction_uses_four_arguments",
                        "tests::concurrent_four_field_construction_respects_the_argument_register_budget"),
    },
    "no-borrow": {
        "fai-rc": ("borrow_slots::tests::releasing_the_parent_before_the_field_keeps_release_order",),
    },
    "no-map-reuse": {
        "fai-rc": ("cases::lenpres_map_does_not_preserve",),
    },
    "no-inline": {"fai-rc": (mutual.LAMBDA,)},
}


def targets():
    """Select every compiler phase library and the individual integration targets."""
    return {*LIBRARIES, cache.DRIVER} | {f"{pkg}::{name}" for pkg, names in SUITES.items() for name in names}


def binaries(root, profile):
    args = ["cargo", "test", "--locked", "--no-run", "--profile", profile, "--lib",
            "--message-format=json-render-diagnostics"]
    for package in sorted({*LIBRARIES, cache.DRIVER} | SUITES.keys()):
        args.extend(["-p", package])
    for tests in SUITES.values():
        for name in tests:
            args.extend(["--test", name])
    messages = subprocess.check_output(args, cwd=root, env={**os.environ, "FAI_BUILD_PROFILE": profile})
    result = {}
    for message in messages.splitlines():
        item = json.loads(message)
        if item["reason"] != "compiler-artifact" or not item.get("executable"):
            continue
        target = item["target"]
        package = Path(target["src_path"]).relative_to(root / "crates").parts[0]
        if target["kind"] == ["lib"] and (package in LIBRARIES or package == cache.DRIVER):
            name = package
        elif target["kind"] == ["test"] and target["name"] in SUITES.get(package, ()):
            name = package + "::" + target["name"]
        else:
            continue
        check(name not in result, f"duplicate test binary for {name}")
        result[name] = Path(item["executable"])
    expected = targets()
    check(expected == result.keys(), f"unexpected test selection: {expected ^ result.keys()}")
    return result


def list_tests(binary, *, properties=False):
    skip = () if properties else TESTS
    output = subprocess.check_output([binary, "--list", "--format=terse", *skip],
                                     text=True, timeout=60)
    cases = [line.removesuffix(": test") for line in output.splitlines() if line.endswith(": test")]
    check(cases and len(set(cases)) == len(cases), f"missing or duplicate tests for {binary}")
    return sorted(cases)


def run_tests(root, name, binary, folder, names, replay=None, *, mode="execution"):
    folder.mkdir()
    # Capture and replay must generate the same ordered cases, independently
    # of a local trial count, persisted counterexamples or shrinking settings.
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PROPTEST_", "FAI_BOOTSTRAP_"))}
    env.update(FAI_BOOTSTRAP_CASES=str(folder.resolve()), INSTA_UPDATE="no",
               PROPTEST_RNG_SEED=str(PROPERTY_SEED), PROPTEST_DISABLE_FAILURE_PERSISTENCE="1")
    selective = (name in PROPERTY_GROUPS or name in {"fai-tests::retained_images", cache.DRIVER}
                 or name.removeprefix("fai-tests::") in history.EXTRA.keys() | OWNERSHIP_QUERIES.keys()
                 or name == "fai-tests::perceus_storage")
    options = ["--exact", *names] if selective else list(TESTS)
    if replay is not None:
        check((name == "fai-codegen" or mode == "queries") and names, "unexpected replay selection")
        env[REPLAYS[mode]] = str(replay.resolve(strict=True))
        env["RUST_BACKTRACE"] = "0"
        options = ["--exact", *names]
    crate = name.partition("::")[0]
    with ExitStack() as stack:
        if name in {cache.BINARY, cache.DRIVER}:
            env["TMPDIR"] = stack.enter_context(tempfile.TemporaryDirectory(dir=folder.resolve()))
        if name == cache.DRIVER:
            work = Path(env["TMPDIR"])
            env.update(FAI_CACHE_PROFILE_CASE=str(work), FAI_CACHE_DIR=str(work / "cache"))
            available = list_tests(binary, properties=True)
            same("selected driver tests", cache.driver_cases(available), names)
        result = subprocess.run([binary, "--format=pretty", "--test-threads=1", *options],
                                cwd=root / "crates" / crate, env=env, capture_output=True, timeout=3600)
        if name == cache.DRIVER and result.returncode == 0:
            cache.capture_driver(folder, work, available)
    (folder / "stdout").write_bytes(result.stdout)
    (folder / "stderr").write_bytes(result.stderr)
    if replay is None:
        check(result.returncode == 0, f"{name}: Rust tests failed; see {folder}")
    results = re.findall(r"^test (\S+) \.\.\. (ok|FAILED)$", result.stdout.decode(), re.M)
    check(sorted(test for test, _ in results) == names, f"{name}: incomplete test run; see {folder}")
    failed = [test for test, status in results if status != "ok"]
    check(result.returncode == (101 if failed else 0), f"{name}: unexpected exit {result.returncode}")
    return failed


def read_cases(folder, name, names, *, receipts=False):
    records = defaultdict(list)
    seen = set(names)
    for path in sorted(folder.glob("*.jsonl")):
        for line in path.read_bytes().splitlines():
            entry = json.loads(line)
            test, origin = entry["test"], entry["origin"]
            check(test in seen, f"{name}: unrecognized test identity {test}")
            check(origin.startswith(f"crates/{name.partition('::')[0]}/"),
                  f"{name}: unexpected observation origin {origin!r}")
            if entry["kind"].startswith("query:"):
                entry["kind"] = entry["kind"].removeprefix("query:")
                check(entry["kind"] in observations.QUERIES | history.KINDS | layouts.KINDS | analysis.KINDS | mutual.KINDS
                      | space.KINDS | cache.KINDS | origins.KINDS.keys(),
                      "unsupported query replay")
                entry["query"] = True
            replay = {"replayedIr", "replayedExecution", "replayedQuery"} if receipts else set()
            check(entry["kind"] in observations.FRONT | observations.BACK | observations.EXECUTE
                  | SYNTAX | history.KINDS | layouts.KINDS | analysis.KINDS | mutual.KINDS | space.KINDS | cache.KINDS
                  | origins.KINDS.keys() | replay | {"nativeObject"},
                  f"{name}: unrecognized assertion {entry['kind']}")
            if entry["kind"] in history.KINDS:
                integration = (name.startswith("fai-tests::")
                               and history.SUITES.get(name.partition("::")[2]) == entry["kind"])
                check(entry.get("query") and (integration or history.library_edit(name, entry)),
                      "wrong incremental test binary or query")
                history.revisions(entry)
            if entry["kind"] in space.KINDS:
                expected = "perceus_space" if entry["kind"] == "liveSpace" else "perceus_storage"
                check(entry.get("query") and name == "fai-tests::" + expected, "wrong space test binary")
            if entry["kind"] in layouts.KINDS:
                check(name == "fai-rc", "wrong layout test binary")
                layouts.source(entry)
            if entry["kind"] in mutual.KINDS:
                check(name == "fai-rc", "wrong mutual recursion test binary")
                mutual.identify(entry)
            if entry["kind"] in cache.KINDS:
                check(name == cache.BINARY and test in cache.STEPS and entry.get("query"), "wrong cold cache test")
            if entry["kind"] == "generatedCheck":
                check(name == TYPE_PROPERTIES and entry.get("query"), "wrong generated type-checking test")
            paths = [p for p, _ in entry["files"]]
            check(paths and len(set(paths)) == len(paths) and entry["focus"] in paths,
                  f"invalid file group for {name} {test}")
            check(entry["library"] in {"sdk", "bare", "synthetic", "embedded", "fixture", "object", "origin",
                                      "ownership", "bounds", "type", "literal"},
                  "unknown source origin")
            if entry["library"] in {"ownership", "bounds", "type", "literal"} or entry["kind"] in analysis.KINDS:
                analysis.identify(name, entry)
            if entry["library"] == "origin" or entry["kind"] in origins.KINDS:
                check(origins.KINDS.get(entry["kind"]) == name, "wrong origin fixture owner")
                origins.identify(entry)
            if entry["library"] == "object" or entry["kind"] == "nativeObject":
                check(name == "fai-codegen" and intrinsics.coff_case(entry), "unknown native object request")
            if entry["kind"] == "emittedObject":
                check(name == "fai-tests::retained_images" and entry.get("query") and entry["library"] == "sdk"
                      and entry["origin"] == "crates/fai-tests/bootstrap/retained_images.rs",
                      "unknown object reader")
            if entry["library"] == "fixture":
                check(name == "fai-codegen" and entry["kind"] in {"execute", "instructions"} | replay,
                      "an intrinsic fixture must come from a native assertion")
            records[test].append(entry)
    check(records or name in INTERNAL, f"no exported observations in {name}")
    return {test: records[test] for test in names}


def selected(name, binary):
    available = list_tests(binary, properties=name in PROPERTY_GROUPS or name == cache.DRIVER)
    if name == cache.DRIVER:
        return cache.driver_cases(available)
    if name == "fai-tests::perceus_storage":
        check(set(space.STORAGE) <= set(available), "missing storage assertion")
        return sorted(space.STORAGE)
    target = name.removeprefix("fai-tests::")
    if target in OWNERSHIP_QUERIES:
        extra = set(OWNERSHIP_QUERIES[target])
        edits = set(history.EXTRA.get(target, ()))
        check(extra.isdisjoint(edits) and extra | edits <= set(available), "missing or duplicated ownership test")
        return sorted(extra | edits)
    return history.selected(name, available)


def check_ownership_requests(name, group):
    target = name.removeprefix("fai-tests::")
    for test, kinds in OWNERSHIP_QUERIES.get(target, {}).items():
        check(test in group, f"{name}::{test}: missing ownership assertion")
        same(f"{name}::{test}: ownership queries", kinds, [c["kind"] for c in group[test] if c.get("query")])


def capture(root, programs, dest):
    dest.mkdir()
    corpus = {}
    for name, binary in sorted(programs.items()):
        names = selected(name, binary)
        folder = dest / name.replace("::", "-")
        run_tests(root, name, binary, folder, names)
        cases = read_cases(folder, name, names)
        target = name.removeprefix("fai-tests::")
        for test in history.EXTRA.get(target, ()):
            check(any(c["kind"] in history.KINDS for c in cases[test]), f"{name}::{test}: missing edit observations")
        check_ownership_requests(name, cases)
        print(f"{name}: {len(names)} Rust tests passed; {sum(map(bool, cases.values()))} exported inputs",
              flush=True)
        corpus[name] = cases
    rebuild.write(dest / "cases.json", corpus)
    return corpus


def write_inputs(directory, case):
    """Paths in Rust fixtures are labels only. No input may supply a filesystem path."""
    check(case["library"] in {"sdk", "bare"}, "only unprivileged source groups may be written")
    texts = dict(case["files"])
    entries = [texts.pop(case["focus"]), *texts.values()]
    paths = []
    for index, text in enumerate(entries):
        path = directory / f"source-{index}.fai"
        path.write_bytes(text.encode())
        paths.append(path)
    return paths


def embedded_module(sdk, case):
    """Verify the complete embedded source with no dependency on a display path."""
    [(label, text)] = case["files"]
    module = re.search(r"(?m)^module ([A-Z][A-Za-z0-9_]*)\s*$", text)
    check(module and label == case["focus"], "missing embedded module identity")
    name = module[1]
    files = list((sdk / "std").glob(f"*/{name}.fai"))
    check(len(files) == 1 and files[0].read_bytes() == text.encode(),
          f"embedded source differs from the SDK: {name}")
    return name


def syntax_cases(root, corpus, tools, oracle, directory):
    """Compare the complete observation even for an input from a single lexer assertion."""
    files = {}
    for group in corpus.values():
        for cases in group.values():
            for case in cases:
                if case["kind"] not in SYNTAX:
                    continue
                [(_, text)] = case["files"]
                key = hashlib.sha256(text.encode()).hexdigest()
                files[key] = text
    if not files:
        return {}
    paths = []
    for key, text in sorted(files.items()):
        path = directory / f"{key}.fai"
        path.write_bytes(text.encode())
        paths.append(str(path))
    reference = directory / "reference.jsonl"
    actual = directory / "candidate.jsonl"
    with reference.open("wb") as stream:
        lines = b"".join(rebuild.canonical(path) + b"\n" for path in paths)
        subprocess.run([oracle, "syntax"], input=lines, stdout=stream, cwd=root, check=True, timeout=240)
    bootstrap_corpus.run_candidate(root, tools.candidate, paths, actual)
    results = {}
    with reference.open(encoding="utf-8") as left, actual.open(encoding="utf-8") as right:
        for name, rust, fai in zip(paths, bootstrap_corpus.observations(left),
                                   bootstrap_corpus.observations(right), strict=True):
            key = Path(name).stem
            check(rust["sha256"] == fai["sha256"] == key and rust["path"] == fai["path"] == name,
                  "syntax input identity changed")
            results[key] = (bootstrap_corpus.difference(rust, fai),
                            fai["observation"]["formatted"], rebuild.digest(fai["observation"]))
    return results


def syntax_result(case, results):
    [(_, text)] = case["files"]
    diff, formatted, identity = results[hashlib.sha256(text.encode()).hexdigest()]
    if diff:
        raise Difference("syntax", "matching observations", diff)
    proof = {"syntax": identity}
    if case["kind"] == "format":
        check(case.get("query") is True and isinstance(formatted, str), "missing formatter observation")
        same("format", case["expected"], formatted)
        proof["answer"] = formatted
    return {case["kind"]: 1}, proof


def request(process, action, args):
    check(all(not any(c in str(a) for c in "\r\n\t\0") for a in args),
          "invalid line protocol argument")
    row, _ = scalar.exchange(process, action, args, timeout=180)
    check(row.get("schemaVersion") == 1, f"{action}: missing response version")
    if "error" in row:
        if "compilation" in row and not row["compilation"]["ok"]:
            raise Difference(action, "compilable", [d["code"] for d in row["compilation"]["diagnostics"]])
        raise Difference(action, "valid compiler reply", row["error"])
    check(type(row["ok"]) is bool, f"{action}: missing compiler status")
    return row


def check_trap(status, message, backend):
    if (status == 0 or "fai runtime error: array index out of bounds" not in message
            or "bounds-check elimination unsound" in message):
        raise Difference(backend, "ordinary array bounds fault", [status, message[:500]])


def bounds_trap(process, paths, work, case):
    """Repeat the Rust worker's failure assertions for both execution modes."""
    check(type(case["expected"]) is bool, "invalid bounds control")
    row, _ = scalar.exchange(process, "run", paths, timeout=180)
    worker = services.worker(row)
    same("bounds worker compilation", True, worker["compilation"]["ok"])
    check_trap(0 if worker["ok"] else 1, worker.get("error", ""), "jit bounds")
    row = scalar.validated(request(process, "build", paths))
    same("bounds program compilation", True, row["ok"])
    program = Path(row["program"]).resolve(strict=True)
    check(program.parent.parent == work and program.name == "program", "unexpected bounds program path")
    try:
        run = subprocess.run([program], cwd=work, stdin=subprocess.DEVNULL,
                             capture_output=True, timeout=60)
    finally:
        program.unlink()
    check_trap(run.returncode, run.stderr.decode(), "aot bounds")
    return {"jitBoundsFault": 1, "aotBoundsFault": 1}, {"shadow": case["expected"]}


def execute(process, paths, work, case):
    kind = case["kind"]
    if kind == "boundsTrap":
        return bounds_trap(process, paths, work, case)
    expected = case["expected"][:2]
    check(len(paths) == 1 and expected[0] == 0, "native case needs one successful program")
    if kind != "aot":
        row = services.worker(request(process, "run", paths))
        same("jit", [*expected, ""], [0 if row["ok"] else 1, row.get("stdout"), row.get("stderr")])
        if kind == "jit":
            return {"jit": 1}, None
    row = scalar.validated(request(process, "build", paths))
    if not row["ok"]:
        raise Difference("aot", "compilable", [d["code"] for d in row["diagnostics"]])
    program = Path(row["program"]).resolve(strict=True)
    check(program.parent.parent == work and program.name == "program", "unexpected program path")
    try:
        output, usage = services.execute(program)
    finally:
        program.unlink()
    same("aot", expected, [0, output.decode()])
    counts = usage["counters"]
    if kind in observations.COUNTERS:
        return {"jit": 1, "aot": 1, kind: 1}, {"answer": [0, output.decode(), counts[kind]],
                                               "counters": counts}
    values = [0, output.decode(), counts["allocations"], counts["closureAllocations"],
              counts["partialAllocations"]]
    return ({"aot": 1} if kind == "aot" else {"jit": 1, "aot": 1}), values


class Session:
    """Keep incremental state across source replacements, including failures and repairs."""

    def __init__(self, stack, tools, oracle, folder, *, control=None):
        self.tools, self.oracle, self.folder = tools, oracle, folder
        self.stack = stack
        self.processes = {}
        self.last = None
        self.inspections = {}
        self.fixtures = {}
        self.origins = {}
        self.rejected = {}
        self.fixture_tools = None
        self.analysis = {}
        self.measurements = None
        self.control = control

    def process(self, mode):
        selected = self.control or mode
        check(not self.control or mode == "default", "a control cannot override another experimental setting")
        if mode not in self.processes:
            def command(_, unused, work):
                return self.tools("workspace", selected, work)
            self.processes[mode] = self.stack.enter_context(scalar.session(command, self.folder / mode))
        return self.processes[mode]

    def inspect(self, case, paths):
        kind = case["kind"]
        subject = "-"
        if kind in observations.BACK:
            # Rust's examples generally call their input M.fai; the module
            # declaration, not that display name, determines symbol identity.
            text = dict(case["files"])[case["focus"]]
            module = re.search(r"(?m)^\s*module\s+([A-Za-z_][\w']*)", text)
            check(module, f"missing test module declaration: {text[:100]}")
            subject = module[1] + "." + case["name"]
        shadow = ((kind == "instructions" and case["expected"][1])
                  or (kind == "bounds" and case["expected"][1] == "shadow"))
        mode = "shadow-bounds" if shadow else "default"
        if kind in {"expression", "ownershipGraph", "forcingOrder", "nonWrapper"} | observations.PLACEMENTS:
            # Rust's core() observation precedes optional helper expansion.
            # Keep its calls intact while still testing alias propagation.
            mode = "no-inline"
        if kind in {"boxedControl", "constructorAccess"}:
            # Rust's constructor assertions inspect the intermediate before
            # RC can separate field owners. Disable that later representation
            # change while leaving constructor elimination enabled.
            mode = "no-spread"
        inspect = kind == "instructions"
        key = rebuild.digest([case["files"], case["focus"], subject, case["library"], mode, inspect])
        if kind != "generatedCheck" and self.last is not None and self.last[0] == key:
            return self.last[1:]
        if case["library"] == "embedded":
            name = embedded_module(self.tools.sdk, case)
            row = request(self.process(mode), "inspect-sdk", [name, subject])
            same("embedded module", name, row.get("module"))
        else:
            action = "inspect-bare" if case["library"] == "bare" else "inspect"
            row = request(self.process(mode), action, [subject, *paths])
        check(row["ok"] == (not row["diagnostics"]), "inconsistent frontend status")
        info = None
        if kind == "literal" and case["expected"][1] is None:
            same("invalid magnitude", ["FAI1005"], [item["code"] for item in row["diagnostics"]])
            same("rejected literal has no code", False, "batch" in row)
            return row, {"rejected": True}
        if kind in observations.BACK:
            if not row["ok"]:
                raise Difference("checked", [], [d["code"] for d in row["diagnostics"]])
            info = observations.verify_native(subject, row, self.tools, self.oracle, self.folder,
                                              inspect=inspect)
        self.last = key, row, info
        return row, info

    def observe(self, case):
        kind = case["kind"]
        check(case["library"] != "synthetic", "synthetic trusted sources cannot be replayed")
        if kind in history.KINDS:
            return history.replay(self, case, request)
        if kind in analysis.KINDS:
            return analysis.observe(case, self.analysis)
        if kind == "nativeObject":
            check(intrinsics.coff_case(case), "invalid object observation")
            return {"coffObject": 1}, self.fixture_tools["coff"]
        if kind == "invalidCore" or (kind == "instructions" and rejections.matches(case, self.rejected)):
            row = self.rejected[rejections.key(case)]
            facts = {"recovery": row, "driver": self.fixture_tools}
            if kind == "instructions":
                ir = observations.verify_native("M." + case["name"], row, self.tools, self.oracle,
                                                self.folder, inspect=True)
                self.record_instructions(case, ir)
                facts.update(ir)
                facts["request"] = observations.instruction_bytes(row).decode()
            return rejections.compare(case, facts), facts
        if kind in origins.KINDS:
            key = rebuild.digest(origins.identify(case)[0])
            info = origins.measure(case, self.origins[key])
            info["driver"] = self.fixture_tools
            try:
                return origins.compare(case, info), info
            except Difference as delta:
                return {}, {**info, "difference": vars(delta)}
        if case["library"] == "fixture":
            identity = intrinsics.key(case)
            row = self.fixtures[identity]
            info = {"fixture": identity, "driver": self.fixture_tools}
            if kind == "execute":
                data = intrinsics.execute(case, row, self.tools, self.folder / "intrinsics")
                return {"jit": 1, "aot": 1}, {**data, **info}
            subject = "TextCells." + case["name"]
            ir = observations.verify_native(subject, row, self.tools, self.oracle, self.folder, inspect=True)
            self.record_instructions(case, ir)
            return observations.backend(case, row), {**info, **ir}
        if case["library"] == "embedded":
            check(kind not in observations.EXECUTE, "an embedded source is not an executable")
            paths = ["\0standard:" + embedded_module(self.tools.sdk, case)]
        else:
            paths = write_inputs(self.folder, case)
        if kind in space.KINDS:
            return self.measurements.observe(self, case, paths, request)
        if kind in mutual.KINDS:
            return mutual.observe(self, case, paths, request)
        if kind in layouts.KINDS:
            self.last = None
            row = request(self.process("default"), "inspect-layout", paths)
            check(row["ok"] and not row["diagnostics"], "missing constructor layout")
            facts = {"layout": row["layout"], "answer": layouts.answer(case, row["layout"])}
            try:
                return layouts.verify(case, facts), facts
            except Difference as delta:
                return {}, {**facts, "difference": vars(delta)}
        if kind == "objectKey":
            return self.fingerprint(case, paths)
        if kind == "contractLower":
            return self.contract(case, paths)
        if kind in observations.EXECUTE:
            self.last = None
            mode = "shadow-bounds" if kind == "boundsTrap" and case["expected"] else "default"
            counts, values = execute(self.process(mode), paths, self.folder / mode, case)
            if kind in observations.COUNTERS:
                return counts, values
            return counts, {"execution": values}
        row, info = self.inspect(case, paths)
        if kind == "optionLayout":
            other = request(self.process("no-options"), "inspect", ["M.probe", *paths])
            check(other["ok"] and not other["diagnostics"], "missing ordinary option control")
            proof = observations.verify_native("M.probe", other, self.tools, self.oracle, self.folder)
            facts = {**info, "definition": row["definition"], "instructions": row["batch"], "view": row["typed"],
                     "control": {**proof, "definition": other["definition"], "instructions": other["batch"]},
                     "answer": layouts.option(row["definition"])}
            try:
                return layouts.verify_option(case, facts), facts
            except Difference as delta:
                return {}, {**facts, "difference": vars(delta)}
        if kind == "rejection":
            counts = observations.frontend(case, row, paths[0])
            return counts, {"diagnostics": [[d["code"], *d["span"]] for d in row["diagnostics"]]}
        if kind == "emittedObject":
            # The adapter's final output must be the inspected definition itself.
            # A generated loop would have overwritten the temporary file.
            check(not info["generated"] and not row["generated"], "multiple object reader outputs")
            obj = rebuild.regular(self.folder / "batch.o").read_bytes()
            same("inspected native object", info["object"], hashlib.sha256(obj).hexdigest())
            mode, _ = case["expected"]
            return {kind: 1}, {**info, "answer": [mode, list(obj)],
                               "reader": {key: row[key] for key in ("typed", "definition", "batch")}}
        info = differences.retain(case, row, info)
        if observations.storage_query(case):
            storage = {key: row[key] for key in ("definition", "batch", "resultBounds")}
            if kind in observations.LOOP_ANALYSES:
                storage["loopFacts"] = row["loopFacts"]
            if kind == "escapeArity":
                storage["escape"] = row["escape"]
            info = {**info, "storage": storage}
            if kind in observations.PLACEMENTS:
                subject = ".".join(row["definition"]["id"])
                ordinary = request(self.process("default"), "inspect", [subject, *paths])
                check(ordinary["ok"] and not ordinary["diagnostics"], "missing ordinary closure body")
                proof = observations.verify_native(subject, ordinary, self.tools, self.oracle, self.folder)
                info["inlined"] = {**proof, "definition": ordinary["definition"], "instructions": ordinary["batch"]}
        if kind == "valueBridge":
            evidence = {**info, "bridge": {key: row[key] for key in ("typed", "definition", "batch")}}
            return bridges.verify(case, evidence), evidence
        if kind == "tailGraph":
            proof = {**info, "comparison": {key: row[key] for key in ("definition", "batch")}}
            try:
                return tail.compare(case, proof), proof
            except Difference as delta:
                return {}, {**proof, "difference": vars(delta)}
        if kind == "retainedResult":
            ident = row["module"] + "." + case["name"]
            control = request(self.process("no-inline"), "inspect", [ident, *paths])
            same("retained result control", True, control["ok"])
            baseline = observations.verify_native(ident, control, self.tools, self.oracle, self.folder)
            same("recursive producer", True, observations.constructor_access(row, "@step"))
            value = row["definition"] == control["definition"]
            same("escaping result still uses the shared call", case["expected"], value)
            return {kind: 1}, {**info, "baseline": baseline, "answer": value}
        if kind == "constructorAccess":
            info = {**info, "control": "no-spread"}
        if kind == "peel":
            ident = row["module"] + "." + case["name"]
            control = request(self.process("no-inline"), "inspect", [ident, *paths])
            same("peeling control", True, control["ok"])
            baseline = observations.verify_native(ident, control, self.tools, self.oracle, self.folder)
            result = observations.peeling(case, row, control)
            return {"peel": 1}, {**info, "baseline": baseline, "size": result}
        if kind == "literal" and info.get("rejected"):
            return {"invalidLiteral": 1}, info
        if kind == "instructions":
            self.record_instructions(case, info)
        # Preserve an available typed answer even when the comparison below
        # disagrees. The original assertion must receive the measured value.
        answer = observations.query_answer(case, row, paths[0]) if case.get("query") else None
        try:
            if kind in observations.BACK:
                counts = observations.backend(case, row)
            else:
                counts, info = observations.frontend(case, row, paths[0]), {}
        except Difference as delta:
            if case.get("query"):
                return {}, {**(info or {}), "answer": answer, "difference": vars(delta)}
            if kind in {"instructions", "ownershipGraph"}:
                return {}, {**info, "difference": vars(delta)}
            raise
        if kind == "wholeProgram":
            # Program audit loads the compiler's standard dependency
            # closure. The package workspace also contains unrelated SDK
            # modules. Enumerate exactly the inputs of the audited command.
            checked = scalar.validated(services.run_json(
                [self.tools.candidate, "program", "check", self.tools.sdk, *paths]))
            same("whole program type check", True, checked["ok"])
            names = set(checked["signatures"])
            check(set(case["expected"]) | set(row["bindings"]) <= names,
                  "missing runtime or user definition in ownership audit")
            audit = services.audit(self.tools, self.oracle, paths, names)
            info = {**info, "program": audit}
            counts["programDefinitions"] = audit["definitions"]
        if case.get("query"):
            info = {**info, "answer": answer}
        return counts, info

    def fingerprint(self, case, paths):
        """Always start a new database, even for repeated text in one Rust assertion."""
        self.last = None
        name = "M." + case["name"]
        with tempfile.TemporaryDirectory(dir=self.folder) as tmp:
            work = Path(tmp) / "build"

            def new_session(_, mode, folder):
                return self.tools("workspace", mode, folder)

            with scalar.session(new_session, work) as process:
                row = request(process, "inspect", [name, *paths])
                check(row["ok"] and not row["diagnostics"], "failed object-key inspection")
                proof = observations.verify_native(name, row, self.tools, self.oracle, Path(tmp))
                built = scalar.validated(request(process, "objects", paths))
                [item] = [o for o in built["objects"] if o["name"] == name]
                raw = rebuild.regular(Path(item["object"])).read_bytes()
                key = item["key"]
                check(history.digest(key), "invalid emitted object key")
                stored = rebuild.regular(work.with_suffix(".cache") / key).read_bytes()
                check(stored == hashlib.sha256(key.encode() + raw).digest() + raw, "invalid object cache bytes")
                facts = {**proof, "name": name, "identity": self.tools.identity, "answer": key,
                         "hit": item["hit"], "memory": item["memory"], "artifact": hashlib.sha256(raw).hexdigest(),
                         "request": observations.instruction_bytes(row).decode()}
                return layouts.object_key(case, facts), facts

    def contract(self, case, paths):
        """Observe failure at parsing, resolution or lowering, or verify the emitted predicate."""
        name = "M." + case["name"]
        row, _ = scalar.exchange(self.process("no-inline"), "inspect", [name, *paths], timeout=180)
        same("contract protocol", 1, row["schemaVersion"])
        if "error" in row:
            same("unsupported projection", name + ": missing record offset evidence", row["error"])
            answer, details = [True, []], {"lowering": row["error"]}
        elif not row["ok"]:
            check(row["diagnostics"] and "batch" not in row, "a rejected contract reached emission")
            errors = [[d["code"], d["span"], d["message"]] for d in row["diagnostics"]]
            check(all(d[0] in {"FAI1020", "FAI2001"} for d in errors), "unexpected contract rejection")
            answer, details = [True, []], {"diagnostics": errors}
        else:
            details = observations.verify_native(name, row, self.tools, self.oracle, self.folder)
            lambdas = row["definition"]["lambdas"]
            answer = [False, [[len(fn["parameters"]), len(fn["captures"])] for _, fn in lambdas]]
        same("contract lowering", case["expected"], answer)
        return {"contractLower": 1}, {**details, "answer": answer}

    def record_instructions(self, case, info):
        test = case["test"]
        check(test not in self.inspections, f"multiple instruction requests from {test}")
        _, shadow, concurrent = case["expected"]
        self.inspections[test] = {"name": case["name"], "source": dict(case["files"])[case["focus"]],
                                  "shadow": shadow, "concurrent": concurrent, "ir": info["ir"]}


def verify_replay(test, expected, recorded, answers, instructions, success):
    """An unchanged Rust test must actually receive every measured answer."""
    receipt = "replayedIr" if instructions else "replayedExecution"
    kind = "instructions" if instructions else "execute"
    original = [item for item in recorded if item["kind"] != receipt]
    actual = [item for item in recorded if item["kind"] == receipt]
    check(actual, f"{test}: replay did not reach the assertion")
    same("replay inputs", expected[:len(original)], original)
    if success:
        same("complete replay", expected, original)
    else:
        check(recorded[-1]["kind"] == receipt, f"{test}: failure did not follow the last measurement")
    requests = [item for item in original if item["kind"] == kind]
    same("replay receipt count", len(requests), len(actual))
    trace = []
    for request in original:
        trace.append(request)
        if request["kind"] == kind:
            source = dict(request["files"])[request["focus"]]
            given = answers["ir"] if instructions else answers[source]
            trace.append({**request, "kind": receipt, "expected": given})
    same("delivered measurement", trace, recorded)


def verify_assertions(root, binary, answers, corpus, directory, *, instructions=False):
    if not answers:
        return []
    path = directory / ("instructions.json" if instructions else "executions.json")
    rebuild.write(path, answers)
    tests = sorted(answers)
    dest = directory / ("replayed-instructions" if instructions else "replayed-assertions")
    mode = "instructions" if instructions else "execution"
    failures = run_tests(root, "fai-codegen", binary, dest, tests, path, mode=mode)
    # Each original program and every constituent input of a pair must
    # actually reach the helper again. A failed assertion can stop a test early.
    actual = read_cases(dest, "fai-codegen", tests, receipts=True)
    for test in tests:
        verify_replay(test, corpus[test], actual[test], answers[test], instructions, test not in failures)
    return failures


def verify_queries(test, expected, recorded, supplied, success):
    """Bind each receipt to its preceding request, including repeated reads of one name."""
    delivered = []
    original = []
    pending = False
    for item in recorded:
        if item["kind"] == "replayedQuery":
            check(pending, f"{test}: orphaned query receipt")
            pending = False
            request = original[-1]
            same("query receipt origin", request["origin"], item["origin"])
            same("query receipt source", dict(request["files"])[request["focus"]],
                 dict(item["files"])[item["focus"]])
            same("query receipt definition", request["name"], item["name"])
            kind, value = item["expected"]
            same("query receipt kind", request["kind"], kind)
            delivered.append({"kind": kind, "name": item["name"], "value": value,
                              "source": dict(item["files"])[item["focus"]]})
        else:
            check(not pending, f"{test}: missing query receipt")
            pending = item.get("query", False)
            original.append(item)
    check(delivered, f"{test}: replay did not reach the query assertion")
    same("query inputs", expected[:len(original)], original)
    same("issued queries", sum(item.get("query", False) for item in original), len(delivered))
    same("delivered queries", supplied[:len(delivered)], delivered)
    if success:
        same("complete query inputs", expected, original)
        same("complete query replies", supplied, delivered)
    else:
        check(recorded[-1]["kind"] == "replayedQuery", f"{test}: failure did not follow the last measurement")


def query_replies(cases, result):
    pairs = [(case, item) for case, item in zip(cases, result["observations"], strict=True)
             if case.get("query")]
    if any("answer" not in item.get("evidence", {}) for _, item in pairs):
        check(result["status"] in {"different", "unavailable"}, "missing measured query answer")
        return []
    return [{"kind": case["kind"], "name": case["name"],
             "source": dict(case["files"])[case["focus"]], "value": item["evidence"]["answer"]}
            for case, item in pairs]


def replay_queries(root, name, binary, group, results, directory):
    answers = {}
    for test, cases in group.items():
        values = query_replies(cases, results[test])
        if values:
            answers[test] = values
    if not answers:
        return
    path = directory / f"{name}-queries.json"
    rebuild.write(path, answers)
    tests = sorted(answers)
    dest = directory / f"{name}-assertions"
    failures = run_tests(root, name, binary, dest, tests, path, mode="queries")
    actual = read_cases(dest, name, tests, receipts=True)
    for test in tests:
        passed = test not in failures
        verify_queries(test, group[test], actual[test], answers[test], passed)
        results[test]["queryAssertions"] = passed
        if not passed:
            results[test]["status"] = "different"
    print(f"Original {name} query assertions: {len(tests)-len(failures)}/{len(tests)}", flush=True)


def classify(cases, inputs=None, *, ir=None):
    if not cases:
        return "unmapped"
    if ir is False or any(item.get("difference") for item in cases):
        return "different"
    if any("unavailable" in item for item in cases):
        return "unavailable"
    # A stronger observation must concern the same definition and source.
    # Independent path verification is valuable, but it cannot tell us which
    # optimization a pretty-printed ownership or instruction test asserted.
    if any(item["kind"] in PARTIAL for item in cases):
        if inputs is None:
            return "partial"
        missing, specific = set(), set()
        for item, source in zip(cases, inputs, strict=True):
            key = rebuild.digest([source[k] for k in ("library", "files", "focus", "name")])
            if item["kind"] == "instructions" and ir is True:
                specific.add(key)
            elif item["kind"] in PARTIAL:
                missing.add(key)
            elif item["kind"] != "ownership":
                specific.add(key)
        if missing - specific:
            return "partial"
    return "observed"


def selections(corpus):
    for mode, binaries in CONTROLS.items():
        subset = {}
        for name, tests in binaries.items():
            group = corpus.get(name, {})
            selected = {test: group[test] for test in tests if test in group}
            if selected:
                subset[name] = selected
        if subset:
            yield mode, subset


def control_results(mode, subset, results):
    """Rebuild one control inventory from the evidence attached to its original tests."""
    controls = {}
    for binary, tests in subset.items():
        controls[binary] = {}
        for test, inputs in tests.items():
            ordinary = results[binary][test]
            sample = ordinary["controls"][mode]
            key = ("instructionAssertions" if mode == "no-tokens" else
                   "originalAssertions" if binary == "fai-codegen" else "queryAssertions")
            check(sample[key] is True and key in ordinary and sample["status"] == "observed"
                  and not sample.get("controls"), f"{test}: missing successful {mode} assertion")
            if mode == "no-static" and binary == "fai-tests::perceus_space":
                space.chunk_control(inputs, ordinary, sample)
            elif mode == "no-map-reuse":
                differences.map_control(inputs, ordinary, sample)
            elif mode == "no-inline":
                mutual.control(inputs, ordinary, sample)
            elif mode == "no-static":
                field = "execution" if key == "originalAssertions" else "answer"
                def allocations(record):
                    rows = [entry["evidence"][field] for entry in record["observations"]]
                    same("record outputs", [item["expected"][:2] for item in inputs],
                         [row[:2] for row in rows])
                    return [row[2] for row in rows]
                unique, shared = allocations(ordinary)
                local, copied = allocations(sample)
                check(unique == shared and copied == local + 1 and unique <= local,
                      "incorrect permanent or dynamic record cost")
            controls[binary][test] = sample
    inventory(subset, controls, check_controls=False)
    return controls


def run(root, tools, oracle, programs, corpus, directory, *, control=None):
    results, answers = {}, {}
    with tempfile.TemporaryDirectory(dir=directory) as tmp, ExitStack() as stack:
        active = Session(stack, tools, oracle, Path(tmp), control=control)
        active.analysis = analysis.prepare(root, tools, corpus, Path(tmp))
        if any(case["kind"] in space.KINDS for group in corpus.values()
               for cases in group.values() for case in cases):
            active.measurements = space.Worker(root, tools, Path(tmp))
        active.fixtures, active.fixture_tools, active.origins, active.rejected = intrinsics.prepare(
            root, tools, corpus, Path(tmp) / "intrinsics")
        syntax = syntax_cases(root, corpus, tools, oracle, Path(tmp))
        for binary, group in sorted(corpus.items()):
            by_test = {}
            for test, cases in sorted(group.items()):
                if binary == cache.BINARY:
                    by_test[test] = cache.replay(tools, active.folder, cases)
                    continue
                if binary == TYPE_PROPERTIES and test == "inference_is_deterministic":
                    # Alternate between independent databases for the two
                    # invocations on each generated source.
                    other = Path(tmp) / "independent"
                    other.mkdir()
                    second = Session(stack, tools, oracle, other)
                else:
                    second = active
                recorded, executions = [], {}
                for i, case in enumerate(cases):
                    entry = {"kind": case["kind"], "input": rebuild.digest(case)}
                    recorded.append(entry)
                    if case["library"] == "synthetic":
                        entry["unavailable"] = "requires a synthetic standard-library origin"
                        continue
                    try:
                        if case["kind"] in SYNTAX:
                            counts, detail = syntax_result(case, syntax)
                        else:
                            counts, detail = (second if i % 2 else active).observe(case)
                    except Difference as delta:
                        entry["difference"] = vars(delta)
                        continue
                    if "difference" in detail:
                        entry["difference"] = detail.pop("difference")
                    entry.update(assertions=counts, evidence=detail)
                    if case["kind"] == "execute":
                        source = dict(case["files"])[case["focus"]]
                        current = detail["execution"]
                        same("repeat execution", executions.setdefault(source, current), current)
                status = classify(recorded, cases)
                by_test[test] = {"status": status, "observations": recorded}
                if status in {"observed", "partial"} and executions:
                    check(binary == "fai-codegen", "unknown execution helper")
                    answers[test] = executions
            results[binary] = by_test
            if any(case.get("query") for inputs in group.values() for case in inputs):
                replay_queries(root, binary, programs[binary], group, by_test, directory)
            rebuild.write(directory / "results.json", results)
            print(binary, dict(Counter(item["status"] for item in by_test.values())), flush=True)
    if answers:
        failures = verify_assertions(root, programs["fai-codegen"], answers, corpus["fai-codegen"], directory)
        for name in answers:
            test = results["fai-codegen"][name]
            test["originalAssertions"] = name not in failures
            if name in failures:
                test["status"] = "different"
        print(f"Original code generator assertions: {len(answers)-len(failures)}/{len(answers)}",
              flush=True)
    if active.inspections:
        inspections = active.inspections
        group = corpus["fai-codegen"]
        failures = verify_assertions(root, programs["fai-codegen"], inspections, group, directory,
                                     instructions=True)
        for name in inspections:
            test = results["fai-codegen"][name]
            test["instructionAssertions"] = name not in failures
            test["status"] = classify(test["observations"], group[name], ir=name not in failures)
        print(f"Original instruction assertions: {len(inspections)-len(failures)}/{len(inspections)}",
              flush=True)
    if not control:
        for mode, subset in selections(corpus):
            target = directory / mode
            target.mkdir()
            print(f"Replaying original assertions with {mode}", flush=True)
            alternative = run(root, tools, oracle, programs, subset, target, control=mode)
            for binary, tests in alternative.items():
                for test, result in tests.items():
                    results[binary][test].setdefault("controls", {})[mode] = result
            control_results(mode, subset, results)
    rebuild.write(directory / "results.json", results)
    return results


def inventory(corpus, results, *, check_controls=True):
    """Describe exactly what a test contributed. A reused input alone proves no assertion."""
    same("test binaries", sorted(corpus), sorted(results))
    rows = {}
    expected_controls = defaultdict(set)
    if check_controls:
        for mode, subset in selections(corpus):
            control_results(mode, subset, results)
            for binary, tests in subset.items():
                for test in tests:
                    expected_controls[binary, test].add(mode)
    for name, group in sorted(corpus.items()):
        same(name, sorted(group), sorted(results[name]))
        check_ownership_requests(name, group)
        for test, cases in sorted(group.items()):
            identity = f"{name}::{test}"
            check(identity not in rows, f"duplicate case identity {identity}")
            result = results[name][test]
            recorded = result["observations"]
            if name == cache.BINARY:
                cache.validate(test, cases, recorded)
            if name == TYPE_PROPERTIES:
                check_generated(test, cases, result)
            if any(case["kind"] == "objectKey" for case in cases):
                layouts.key_relations(cases, recorded)
            same(identity, [rebuild.digest(case) for case in cases], [item["input"] for item in recorded])
            types = []
            for index, (case, item) in enumerate(zip(cases, recorded, strict=True)):
                kind = case["kind"]
                same("observation kind", kind, item["kind"])
                if observations.storage_query(case):
                    observations.verify_storage(case, item["evidence"])
                if kind in layouts.KINDS:
                    same("layout observations", layouts.verify(case, item["evidence"]), item["assertions"])
                if kind == "optionLayout":
                    history.check_object(item["evidence"]["control"])
                    same("option observations", layouts.verify_option(case, item["evidence"]), item["assertions"])
                if kind in analysis.KINDS:
                    same("analysis observations", analysis.verify(case, item["evidence"]), item["assertions"])
                if kind in mutual.KINDS:
                    mutual.verify(case, item)
                if kind in observations.PLACEMENTS:
                    history.check_object(item["evidence"]["inlined"])
                    after = observations.placement_after_inlining(case, item["evidence"])
                    types.append("after-inline:" + after)
                if kind == "format":
                    check(case.get("query") is True and result.get("queryAssertions") is True,
                          "missing formatter assertion replay")
                    same("measured formatter result", case["expected"], item["evidence"]["answer"])
                if kind == "rejection":
                    same("rejected source location", sorted(case["expected"]), sorted(item["evidence"]["diagnostics"]))
                if kind == "invalidCore" or "recovery" in item.get("evidence", {}):
                    check(index > 0 and cases[index - 1]["kind"] == "rejection"
                          and rejections.key(cases[index - 1]) == rejections.key(case),
                          "backend recovery needs a refusal of the same source")
                    same("rejected input observations", rejections.compare(case, item["evidence"]), item["assertions"])
                if kind == "instructions" and index > 0 and cases[index - 1]["kind"] == "rejection":
                    check("recovery" in item["evidence"] and result.get("instructionAssertions") is True,
                          "missing rejected instruction replay")
                if kind == "valueBridge":
                    check(index > 0 and cases[index - 1] == {**case, "kind": "abi", "query": True},
                          "a first-class bridge needs the same Rust ABI query")
                    bridges.paired(case, recorded[index - 1], item)
                if kind == "tailGraph":
                    [fn] = case["expected"]
                    check(index > 0 and cases[index - 1] == {**case, "kind": "rc", "expected": len(fn["params"])},
                          "a list loop comparison needs the same checked reference body")
                    facts = item["evidence"]
                    for key in ("owned", "batch", "object", "worker", "typed", "blocks"):
                        same("list loop " + key, recorded[index - 1]["evidence"][key], facts[key])
                    try:
                        counts = tail.compare(case, facts)
                    except Difference as delta:
                        same("recorded list loop difference", vars(delta), item.get("difference"))
                    else:
                        check("difference" not in item, "spurious list loop difference")
                        same("list loop observations", counts, item["assertions"])
                if kind in origins.KINDS:
                    facts = item["evidence"]
                    observed = origins.measure(case, facts["fixture"])
                    same("origin fixture answer", observed["answer"], facts["answer"])
                    check(rebuild.digest(facts["fixture"]["files"]) in facts["driver"]["origins"],
                          "missing origin fixture binding")
                    if "difference" not in item:
                        same("origin checks", origins.compare(case, observed), item["assertions"])
                if "difference" in item:
                    key = f"{kind}!{item['difference']['observation']}"
                elif "unavailable" in item:
                    key = f"{kind}:synthetic"
                else:
                    check(item["assertions"] and sum(item["assertions"].values()) > 0,
                          f"missing assertions for {identity}")
                    if kind in space.KINDS:
                        facts = item["evidence"]
                        same("measured storage", space.project(case, facts["counters"]), facts["answer"])
                        history.check_object(facts)
                    elif kind in observations.COUNTERS:
                        facts = item["evidence"]
                        value = facts["counters"][kind]
                        check(case.get("query") and type(value) is int and value >= 0,
                              f"invalid native counter for {identity}")
                        same("measured program counter", [*case["expected"][:2], value], facts["answer"])
                    elif kind in history.KINDS:
                        same("incremental receipts", item["assertions"], history.validate(case, item["evidence"]))
                    elif kind == "literal" and case["expected"][1] is None:
                        same("rejected literal", {"rejected": True}, item["evidence"])
                    elif kind in observations.BACK:
                        check(item["evidence"]["blocks"] > 0 and item["evidence"]["object"],
                              f"unverified ownership or code for {identity}")
                    key = kind
                types.append(key)
            ir = result.get("instructionAssertions")
            if ir is not None:
                check(type(ir) is bool and any(case["kind"] == "instructions" for case in cases),
                      f"{identity}: unexpected instruction replay")
                types.append("rust-ir-assertions" if ir else "rust-ir-assertions!shape")
            state = classify(recorded, cases, ir=ir)
            requested = bool(query_replies(cases, result))
            check(requested == ("queryAssertions" in result), f"{identity}: missing or unexpected query replay")
            if requested:
                check(type(result["queryAssertions"]) is bool, f"{identity}: invalid assertion result")
                if result["queryAssertions"]:
                    types.append("rust-query-assertions")
                else:
                    types.append("rust-query-assertions!answer")
                    state = "different"
            if state in {"observed", "partial"} and "execute" in types:
                if result["originalAssertions"]:
                    types.append("rust-assertions")
                else:
                    types.append("rust-assertions!counters")
                    state = "different"
            same("test status", state, result["status"])
            controls = result.get("controls", {})
            same("control modes", sorted(expected_controls[name, test]), sorted(controls))
            types.extend(f"control:{mode}" for mode in controls)
            labels = {"lower": "lower-arity", "rc": "rc-arity", "instructions": "instruction-abi"}
            kinds = Counter(labels.get(kind, kind) for kind in types)
            rows[identity] = (state, ",".join(f"{kind}*{count}" if count > 1 else kind
                                              for kind, count in sorted(kinds.items())) or "-")
    return rows


def render_inventory(rows):
    lines = ["Rust test\tResult\tObservations"]
    lines.extend(f"{key}\t{state}\t{types}" for key, (state, types) in sorted(rows.items()))
    return "\n".join(lines) + "\n"


def counts(results):
    by_binary, assertions, executions, blocks = {}, Counter(), Counter(), 0
    instructions, queries, controls = Counter(), Counter(), Counter()
    families = defaultdict(Counter)
    for name, group in results.items():
        by_binary[name] = dict(Counter(entry["status"] for entry in group.values()))
        for entry in group.values():
            controls.update(entry.get("controls", {}).keys())
            if "originalAssertions" in entry:
                executions["passed" if entry["originalAssertions"] else "different"] += 1
            if "instructionAssertions" in entry:
                instructions["passed" if entry["instructionAssertions"] else "different"] += 1
            if "queryAssertions" in entry:
                outcome = "passed" if entry["queryAssertions"] else "different"
                queries[outcome] += 1
                kinds = {item["kind"] for item in entry["observations"]}
                if kinds & (history.KINDS | cache.KINDS):
                    family = "incremental"
                elif kinds & analysis.solver.KINDS:
                    family = "solver"
                elif kinds & analysis.KINDS:
                    family = "analysis"
                elif kinds & space.KINDS:
                    family = "storage"
                elif kinds & observations.COUNTERS:
                    family = "counters"
                else:
                    family = "queries"
                families[family][outcome] += 1
            for item in entry["observations"]:
                assertions.update(item.get("assertions", {}))
                blocks += item.get("evidence", {}).get("blocks", 0)
    return {"suites": by_binary, "observations": dict(assertions),
            "originalAssertions": executions["passed"], "executionAssertions": dict(executions),
            "instructionAssertions": dict(instructions),
            "queryFamilies": {name: dict(items) for name, items in families.items()},
            "queryAssertions": dict(queries), "controls": dict(controls),
            "blockObservations": blocks}


def compare_inventory(path, observed):
    expected = path.read_text(encoding="utf-8").splitlines()
    actual = render_inventory(observed).splitlines()
    difference = sorted(set(expected) ^ set(actual))
    check(actual == expected, f"Rust test inventory changed; review coverage.tsv: {difference[:8]}")


def counterparts(path):
    """Explicit many-to-many links from Rust assertions to Fai-native unit cases."""
    header, *lines = path.read_text(encoding="utf-8").splitlines()
    check(header == "Rust test\tFai module\tCase" and lines, "invalid counterpart file")
    groups = defaultdict(set)
    for line in lines:
        rust, module, case = line.split("\t")
        check(rust.startswith("fai-") and "::" in rust and re.fullmatch("[A-Z][A-Za-z0-9]*", module)
              and case and (module, case) not in groups[rust], f"invalid counterpart: {line}")
        groups[rust].add((module, case))
    return groups


def verify_counterparts(groups, identities, *, properties=None):
    counts = Counter((module, leaf) for module, _, leaf in identities)
    generated = {tuple(pair) for pair in properties or []}
    for rust, tests in groups.items():
        for pair in tests:
            check(counts[pair] == 1, f"{rust}: missing or ambiguous Fai counterpart {pair}")
            if properties is not None and is_property(rust):
                check(pair in generated, f"{rust}: expected a generated Fai property at {pair}")


def worker_parents(corpus, rows):
    """Account for libtest entry points that do nothing without a parent selection."""
    workers = {}
    for binary, test, kind, count in (
        ("fai-syntax", "nesting_tests::nesting_worker", "syntax", 15),
        ("fai-tests::bounds_safety", "bounds_worker", "boundsTrap", 17),
    ):
        group = corpus.get(binary, {})
        if test not in group:
            continue
        worker = f"{binary}::{test}"
        check(not group[test] and rows[worker] == ("unmapped", "-"),
              f"{worker}: worker acquired its own assertions")
        parents = {}
        for name, sources in group.items():
            if kind == "syntax" and not name.startswith(("nesting_tests::deep", "nesting_tests::truncated_")):
                continue
            for source in sources:
                if source["kind"] == kind:
                    parent = f"{binary}::{name}"
                    check(rows[parent] == ("observed", kind) and parent not in parents,
                          f"{worker}: parent did not verify the complete observation: {parent}")
                    # Test names identify parents, but cannot make two
                    # copies of the same worker request distinct.
                    parents[parent] = rebuild.digest({key: value for key, value in source.items()
                                                      if key not in {"test", "origin"}})
        check(len(parents) == len(set(parents.values())) == count, f"{worker}: incomplete parent set")
        workers[worker] = parents
    return workers


def linked(rows, groups, workers=None):
    check(groups.keys() <= rows.keys(), f"missing Rust tests: {groups.keys() - rows.keys()}")
    workers = workers or {}
    check(workers.keys() <= rows.keys() and not workers.keys() & groups.keys(),
          "unknown or double-counted worker")
    result = {}
    for rust, (state, types) in rows.items():
        if rust in workers:
            check(state == "unmapped" and workers[rust], "worker must have distinct parent observations")
            state, types = "worker", f"verified-parents*{len(workers[rust])}"
        if rust in groups:
            if state == "unmapped":
                state = "counterpart"
            refs = ",".join(sorted({module for module, _ in groups[rust]}))
            types = "Fai:" + refs if types == "-" else f"{types},Fai:{refs}"
        check(state in {"observed", "worker"} or rust in groups,
              f"{rust} needs an observation or a Fai counterpart")
        result[rust] = state, types
    return result


def summarize(corpus, results, groups):
    raw = inventory(corpus, results)
    workers = worker_parents(corpus, raw)
    rows = linked(raw, groups, workers)
    summary = counts(results)
    summary["suites"] = {
        binary: dict(Counter(rows[f"{binary}::{test}"][0] for test in group))
        for binary, group in corpus.items()
    }
    summary["counterparts"] = len(groups)
    summary["workers"] = workers
    summary["differences"] = differences.reviewed(corpus, results)
    summary["properties"] = properties(corpus)
    summary["cases"] = rebuild.digest(corpus)
    summary["results"] = rebuild.digest(results)
    return rows, summary


def is_property(name):
    return name.startswith(TYPE_PROPERTIES + "::") or "proptest" in name or "prop_test" in name


def check_generated(test, inputs, result):
    """Count generated trials separately from repeated checks or truncated matches."""
    check(result.get("queryAssertions") is True, "generated property did not pass its original assertion")
    local = test == "local_binding_of_int_expr_infers_int"
    for source, item in zip(inputs, result["observations"], strict=True):
        check(source["kind"] == ("local" if local else "generatedCheck") and source.get("query")
              and "difference" not in item, "incomplete generated type observation")
        answer, actual = source["expected"], item["evidence"]["answer"]
        if local:
            same("generated local", answer, actual)
        else:
            observations.generated_check(answer, actual)
    if test == "inference_is_deterministic":
        same("independently repeated sources", inputs[::2], inputs[1::2])
        same("independent checker reports", result["observations"][::2], result["observations"][1::2])
        trials = len(inputs) // 2
    elif test == "union_match_exhaustiveness_tracks_constructor_count":
        trials = sum(not row["expected"][1] for row in inputs)
    else:
        trials = len(inputs)
    same("complete generated trials", 256, trials)


def properties(corpus):
    """One property can issue many reads. Count tests, source groups and requests separately."""
    tests = {}
    for group, entries in corpus.items():
        for test, inputs in entries.items():
            if not is_property(group + "::" + test):
                continue
            check(group in PROPERTY_GROUPS, f"unexpected property target: {group}")
            sources = {rebuild.digest([item["library"], item["files"], item["focus"]]) for item in inputs}
            tests[group + "::" + test] = {"requests": len(inputs), "sources": len(sources)}
    return {"seed": PROPERTY_SEED, "count": len(tests), "recorded": sum(bool(v["requests"]) for v in tests.values()),
            "requests": sum(v["requests"] for v in tests.values()), "tests": tests}


def qualify(root, tools, oracle, directory, profile):
    """Only a live, successful reference run can supply the inputs to qualification."""
    directory.mkdir()
    programs = binaries(root, profile)
    identities = {key: compiler.file_digest(path) for key, path in programs.items()}
    corpus = capture(root, programs, directory / "reference")
    results = run(root, tools, oracle, programs, corpus, directory)
    mapping = directory / "counterparts.tsv"
    shutil.copyfile(root / "bootstrap/counterparts.tsv", mapping)
    rows, summary = summarize(corpus, results, counterparts(mapping))
    sources = differences.assertion_sources(root)
    sites = differences.failure_sites(directory, results, sources)
    rebuild.write(directory / "failure-sites.json", {"sources": sources, "sites": sites})
    (directory / "coverage.tsv").write_text(render_inventory(rows), encoding="utf-8")
    summary["compiler"] = compiler.file_digest(tools.candidate)
    analysis.receipt(results, summary["compiler"], analysis.identity(root))
    summary["reference"] = identities
    rebuild.write(directory / "observations.json", summary)
    check(identities == {key: compiler.file_digest(path) for key, path in programs.items()},
          "reference binaries changed during replay")
    compare_inventory(root / "bootstrap/test-coverage.tsv", rows)
    return summary
