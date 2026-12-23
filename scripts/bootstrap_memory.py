"""Build the isolated compiler for ownership tests that inspect library internals."""

from functools import cache
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile

from bootstrap_native import check
from bootstrap_differences import operations
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import bootstrap_services as services
import compiler


FIXTURES = compiler.ROOT / "bootstrap/fixtures/memory"


@cache
def approved():
    lines = rebuild.regular(FIXTURES / "extensions.tsv").read_text(encoding="utf-8").splitlines()
    check(lines[0] == "Rust suite\tModule\tSHA-256 of appended UTF-8", "invalid library fixture list")
    result = {}
    for line in lines[1:]:
        suite, module, key = line.split("\t")
        check(re.fullmatch("[a-z_]+", suite) and re.fullmatch("[A-Z][a-zA-Z]*", module)
              and re.fullmatch("[a-f0-9]{64}", key) and key not in result, "invalid library addition")
        result[key] = suite, module
    return result


def extension(data, test=None):
    """Only the exact reviewed suffix may extend its own module in the test executable."""
    path, text = data["extension"]
    check(isinstance(text, str) and text and data["mode"] == "default", "invalid library fixture")
    key = hashlib.sha256(text.encode()).hexdigest()
    check(key in approved(), f"unknown test extension: {path}, {key}")
    suite, module = approved()[key]
    if test is not None:
        same("library fixture owner", suite, test.partition("::")[0])
    if module == "Pairs":
        check(path == "<std>/Pairs.fai" and text.startswith("module Pairs\n") and path not in data["standard"],
              "invalid synthetic table module")
    else:
        check(path in data["standard"] and path.endswith(f"/{module}.fai") and text.startswith("\n"),
              "unexpected library fixture target")
    if path == data["focus"]:
        check(not data["files"] and module in {"Http", "TextPairs", "Pairs"}, "unexpected library entry")
    else:
        check(data["focus"] in data["files"] and module not in {"Http", "TextPairs", "Pairs"},
              "expected an ordinary entry")
    return key, module, text


def physical(scope):
    return "TextCells" if scope == "Pairs" else scope


def fingerprint(text):
    return hashlib.sha256(text.encode()).hexdigest()


def dependency_scope(data):
    """Check both owners independently of the identical module and export names."""
    expected = {"app/App.fai": ["app", {"left": "left", "right": "right"}],
                "left/Math.fai": ["left", {}], "right/Math.fai": ["right", {}]}
    same("dependency owners", expected, data["owners"])
    check(data["focus"] == "app/App.fai" and data["files"].keys() == expected.keys()
          and all(data["files"][f"{key}/Math.fai"].startswith("module Math\n") for key in ("left", "right")),
          "invalid same-named dependency inputs")
    return "P" + fingerprint("app") + "$L$App"


def dependency_values():
    return {"P" + fingerprint(key) + "$L$Math.value" for key in ("left", "right")}


def verify_dependencies(units):
    """Nullary values have direct entries. Check both modules and the importing call sites."""
    caller = units["P" + fingerprint("app") + "$L$App.compute"]
    calls = [op["call"][0] for block in caller["functions"][0]["blocks"] for op in block["ops"]
             if isinstance(op, dict) and "call" in op]
    for owner, value in (("left", 10), ("right", 20)):
        name = "P" + fingerprint(owner) + "$L$Math.value"
        body = units[name]
        symbol = "ff_" + fingerprint(name) + "__i"
        [entry] = [f for f in body["functions"] if f["export"]]
        same("dependency entry", {"name": symbol, "params": [], "returns": ["i64"]}, entry["signature"])
        same("dependency initializer", [["i64", value]],
             [op["const"] for block in entry["blocks"] for op in block["ops"]
              if isinstance(op, dict) and "const" in op])
        check(not body["settings"]["pic"] and calls.count(symbol) == 1, "missing dependency call in worker")


def package_scope(data, scope, expected=None):
    """Check the original SQL fixture's four library scopes and all direct dependencies."""
    packages = {
        "sql": {"uuid": "uuid-fixture"},
        "sqlite": {"sql": "sql-fixture", "uuid": "uuid-fixture"},
        "uuid": {},
    }
    app = "sqlite-app-fixture"
    check(data["focus"] == "SqliteTest.fai" and data["owners"].keys() == data["files"].keys(),
          "missing or misplaced package sources")
    observed = {p: {} for p in packages}
    for path, (owner, deps) in data["owners"].items():
        if path == data["focus"]:
            same("SQL application owner", [app, {"sql": "sql-fixture", "sqlite": "sqlite-fixture"}], [owner, deps])
            continue
        package = owner.removesuffix("-fixture")
        label = Path(path)
        check(package in packages and label.parts[-4:-1] == ("packages", package, "src")
              and label.suffix == ".fai" and label.name not in observed[package], "unknown SQL source")
        same("SQL package bindings", [package + "-fixture", packages[package]], [owner, deps])
        observed[package][label.name] = fingerprint(data["files"][path])
    check(all(observed.values()), "missing SQL dependency")
    if expected is not None:
        same("SQL fixture sources", expected, observed)
    return f"P{fingerprint(app)}$L${scope}"


def package_request(directory, data):
    """Transport source keys through the compiler's own workspace protocol."""
    fields = ["fai-workspace-1", "image", fingerprint(data["focus"])]
    for label, text in data["files"].items():
        owner, deps = data["owners"][label]
        path = fingerprint(label)
        (directory / f"{path}.fai").write_bytes(text.encode())
        role = "selected" if label == data["focus"] else "dependency"
        fields.extend(["source", path, "read", fingerprint(owner), "L", role])
        for alias, target in sorted(deps.items()):
            fields.extend(["use", path, alias, fingerprint(target)])
    (directory / "request").write_bytes("\0".join([*fields, "end"]).encode())


def byte_class(name, unit):
    """Reconstruct all scalar answers and vector masks from the fixture's accepted byte set."""
    tables = [d for d in unit["data"] if d["name"].startswith("class_")]
    accepted = {
        "Bytes.fixedSpan": set(range(63, 127)) | set(range(128, 256)),
        "Bytes.fixedText": {63, 169, 195},
    }
    check(name in accepted.keys() | {"Bytes.varyingText", "Bytes.varyingSpan"}, "unexpected byte class")
    base = "fai_bytes_span_" if name.endswith("Span") else "fai_string_bytes_all_"
    calls = [(block, index, op["call"]) for block in unit["functions"][0]["blocks"]
             for index, op in enumerate(block["ops"])
             if isinstance(op, dict) and "call" in op and op["call"][0].startswith(base)]
    same("native class reader", [base + ("table" if name in accepted else "raw")],
         [symbol for _, _, (symbol, _) in calls])
    [(block, pos, (_, args))] = calls
    if name not in accepted:
        check(not tables and len(args) == (4 if name.endswith("Span") else 5),
              "a variable class requires every dynamic input")
        return
    [data] = tables
    check(not data["writable"] and not data["export"] and not data["relocations"] and data["align"] == 8
          and pos > 0 and block["ops"][pos - 1] == {"address": data["name"]},
          "expected a read-only byte class")
    check(all(isinstance(op, dict) and op.keys() <= {"const", "address", "bin"} for op in block["ops"][:pos]),
          "unknown register before class lookup")
    same("class address passed to the reader", [*range(len(block["params"])), len(block["params"]) + pos - 1], args)
    expected = [0] * 288
    for byte in accepted[name]:
        expected[byte] = 1
        expected[256 + (byte >> 7) * 16 + byte % 16] |= 1 << ((byte // 16) % 8)
    same("scalar and vector class", expected, data["bytes"])


def array_release(name, unit, proof):
    """The serialized fast path may free only a local sole owner of a childless array."""
    definition = proof["definition"]
    same("array release ownership", proof["owned"], rebuild.digest(definition))
    same("array release definition", name, ".".join(definition["id"]))
    entry = definition["entry"]
    leaf = name != "Main.integers"
    operations_used = [step[3][1][0] for b in entry["blocks"] for step in b["steps"]
                       if step[0] == "eval" and step[3][0] == "native"]
    same("array element evidence", ["repeatLeaf" if leaf else "repeat"],
         [op for op in operations_used if op in {"repeat", "repeatLeaf"}])
    blocks = unit["functions"][0]["blocks"]
    released = {i for i, b in enumerate(blocks) if any(s == "fai_free" for s, _ in operations([b], "call"))}
    same("leaf release selection", leaf, bool(released))
    guards = set()
    for block in blocks:
        exit = block["exit"]
        if not isinstance(exit, dict):
            continue
        check("jump" not in exit or exit["jump"][0] not in released, "unguarded array free")
        branch = exit.get("branch")
        check(not branch or branch[2][0] not in released, "inverted array free")
        if not branch or branch[1][0] not in released:
            continue
        test, (fast, args), (fallback, slow) = branch
        check(fast not in guards and test == len(block["params"]) + len(block["ops"]) - 1,
              "unverified branch to a buffer release")
        guards.add(fast)
        head, check_count = block["ops"][-2:]
        check(isinstance(head, dict) and "atomicLoad" in head, "missing atomic array count")
        owner = head["atomicLoad"]
        same("whole header equals one local reference", {"imm": ["eq", test - 1, 1]}, check_count)
        check(args.count(owner) == slow.count(owner) == 1, "missing or ambiguous leaf owner")
        local = args.index(owner)
        same("zero count before freeing without a scan",
             [{"const": ["i64", 0]}, {"store": [len(blocks[fast]["params"]), local, 0]},
              {"call": ["fai_free", [local]]}], blocks[fast]["ops"])
        same("shared buffer decrements normally", [{"call": ["fai_drop", [slow.index(owner)]]}],
             blocks[fallback]["ops"])
    same("guarded buffer frees", sorted(released), sorted(guards))
    check("fai_drop" in {name for name, _ in operations(blocks, "call")}, "missing array release")


def fixtures(requests):
    """Bake verified additions into the driver. Its command line cannot supply library bytes."""
    selected = {}
    for data in requests.values():
        if "extension" in data:
            key, module, text = extension(data)
            selected[key] = (physical(module), text)
    lines = ["module MemoryFixtures", "", "internal lookup : String -> Option (String * String)",
             "let lookup key =", "  match key with"]
    for key, (module, text) in sorted(selected.items()):
        check(all(ord(char) >= 32 or char in "\t\n\r" for char in text), "unexpected control in fixture")
        lines.append(f'  | "{key}" -> Some ("{module}", {json.dumps(text, ensure_ascii=False)})')
    lines.append("  | _ -> None")
    return ("\n".join(lines) + "\n").encode()


def build(root, tools, requests, folder):
    source = folder / "MemoryFixtures.fai"
    source.write_bytes(fixtures(requests))
    entry = rebuild.regular(FIXTURES / "MemoryImages.fai")
    files = [entry, source, *services.compiler_files(root)[1:]]
    row, _ = services.build(tools, folder / "memory-compiler", files, timeout=900)
    program = rebuild.regular(Path(row["program"]))
    return program, {"compiler": compiler.file_digest(tools.candidate), "driver": compiler.file_digest(program),
                     "fixtures": compiler.file_digest(source), "entry": compiler.file_digest(entry)}


def invoke(driver, tools, data, names, paths, directory):
    program, provenance = driver
    check(compiler.file_digest(program) == provenance["driver"], "library fixture compiler changed")
    key = extension(data)[0] if "extension" in data else "-"
    check(names, "no library fixture exports")
    exports = ",".join(sorted(names))
    if "owners" in data:
        with tempfile.TemporaryDirectory(dir=directory) as tmp:
            package_request(Path(tmp), data)
            mode = "packages-native" if data.get("transport") == "native" else "packages"
            command = [program, tools.sdk, mode, "-", exports, tmp]
            result = subprocess.run(command, cwd=directory, capture_output=True, check=True, timeout=240)
    else:
        command = [program, tools.sdk, data.get("transport", "jit"), key, exports, *paths]
        result = subprocess.run(command, cwd=directory, capture_output=True, check=True, timeout=240)
    check(not result.stderr, f"unexpected fixture stderr: {result.stderr[:240]!r}")
    lines = iter(result.stdout.splitlines())
    row = json.loads(next(lines))
    check(row.get("ok"), f"library fixture {key}: {str(row)[:600]}")
    views = dict(zip(sorted(names), map(json.loads, lines), strict=True))
    check(all(view.get("ok") for view in views.values()), "missing library fixture export")
    return row, views
