"""Replay the inline contract leak guards using their original binders, seeds and inputs."""

from collections import defaultdict
import gzip
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile

from bootstrap_intrinsics import encode
from bootstrap_native import check
from bootstrap_observations import same
import bootstrap_rebuild as rebuild
import compiler


INLINE = {
    "math_contracts_pass", "lists_contracts_pass", "tail_loops_contracts_pass", "algebra_contracts_pass",
    "tuples_contracts_pass", "properties_contracts_pass", "cart_contracts_pass", "chars_contracts_pass",
    "patterns_contracts_pass", "geometry_contracts_pass", "streams_contracts_pass",
    "prelude_contracts_pass", "std_modules_contracts_pass", "store_app_contracts_pass",
    "generated_corpus_contracts_pass", "full_corpus_report",
    "a_forall_can_match_an_option_directly", "an_example_can_match_a_result_directly",
    "a_forall_can_match_a_user_union_directly", "a_forall_can_match_a_list_directly",
    "a_forall_can_match_nested_options", "a_match_inside_a_contract_lambda_is_supported",
    "parameter_pattern_executes_inside_a_contract_lambda", "wrapping_a_contract_parameter_in_some_preserves_its_live_alias",
    "cross_file_opaque_record_binder_is_generated", "char_binder_contract_runs", "list_of_char_binder_runs",
    "record_with_char_field_binder_runs", "float_law_holds_without_nan_failures", "array_binder_contract_runs",
    "recursive_array_field_type_generates", "record_binder_contract_runs", "recursive_adt_contract_runs",
    "passing_contract_run_is_clean", "rose_tree_collection_recursion_runs", "mutually_recursive_adts_run",
    "opaque_headers_generate_logical_fields_and_preserve_value_semantics",
    "custom_header_generators_override_the_native_storage_generator",
}
TESTS = {"contracts::" + test for test in INLINE} | {
    "array_sort::standard_array_contracts_hold",
    "list_sort::standard_list_contracts_hold",
    "hash_update::standard_and_sample_update_contracts_hold",
    "named_suites::embedded_testing_helpers_satisfy_their_contracts",
    "ordered_arrays::contract_harness_emits_single_operation_loops",
    "sroa::contracts_over_aggregate_function_pass",
}


def entries(name, row):
    data = row["input"]
    check(data.get("transport") == "contracts" and data["mode"] == "default"
          and not {"built", "exit", "lookups", "entries", "fault", "object"} & row.keys(),
          "unexpected contract transport")
    count = 16 if name == "contracts::generated_corpus_contracts_pass" else 100
    same("contract generator settings", {"seed": 0, "trials": count, "maxSize": 100}, data["config"])
    check(all(type(v) is int for v in data["config"].values()), "invalid contract generator settings")
    selected = data["selected"]
    check(selected and data["focus"] == selected[0] and len(set(selected)) == len(selected)
          and set(selected) <= data["files"].keys() | data["standard"].keys()
          and not data["files"].keys() & data["standard"].keys() and "extension" not in data,
          "invalid contract selection")
    results = row["contracts"]
    check(row["ok"] is True and row["passed"] == row["total"] == len(results)
          and row["leaked"] == row["notRun"] == 0
          and all(type(row[k]) is int for k in ("passed", "total", "leaked", "notRun")),
          "missing, failed or leaking contract")
    ordinals = defaultdict(int)
    for file, ordinal, kind, status, seed, trials, size in results:
        check(file in selected and type(ordinal) is int and ordinal == ordinals[file]
              and kind in {"example", "forall"} and status == "passed"
              and all(type(x) is int for x in (seed, trials, size))
              and (seed, trials, size) == (0, count, 100), "incomplete contract execution")
        ordinals[file] += 1
    return {(file, ordinal, kind) for file, ordinal, kind, *_ in results}


def algorithm(name):
    return name.startswith("algorithms::") and name.endswith("_sample_is_valid")


def selection_rows(name, rows):
    """Sample assertions execute the contract suite and then the original workload."""
    if algorithm(name):
        check(len(rows) == 2 and rows[1].get("exit") == 0 and "lookups" not in rows[1],
              "expected an algorithm contract suite followed by its main")
        suite = rows[0]["input"]
        program = rows[1]["input"]
        same("algorithm source and contract selection", {**program, "selected": [program["focus"]],
             "transport": "contracts", "config": suite["config"]}, suite)
        validate(name, rows[:1])
        return rows[1:]
    if name in TESTS:
        validate(name, rows)
        return []
    return rows


def validate(name, rows):
    check(rows and sum(len(entries(name, row)) for row in rows) > 0, "empty contract assertion")
    if name == "contracts::full_corpus_report":
        files = [row["input"]["focus"] for row in rows]
        first = rows[0]["input"]
        check(len(set(files)) == len(files) and set(files) == first["files"].keys() | first["standard"].keys()
              and all(row["input"] == {**first, "focus": file, "selected": [file]}
                       for row, file in zip(rows, files, strict=True)), "partial corpus run")
        if "NamedTests.fai" in files:
            check(not rows[files.index("NamedTests.fai")]["contracts"], "named tests counted as inline contracts")
    else:
        check(len(rows) == 1, "unexpected repeated contract run")


def selection(data):
    users = list(data["files"])
    selectors = []
    for index, path in enumerate(data["selected"]):
        if path in users:
            selector = str(users.index(path))
        else:
            check(path in data["standard"], "unrecognized contract source")
            selector = Path(path).stem
            check(re.fullmatch("[A-Z][A-Za-z0-9]*", selector), "invalid library name")
        selectors.append(f"{index}:{selector}")
    return ",".join(selectors)


def validate_program(program, subject):
    check(program["version"] == 1 and program["entry"] == "program_entry_cell"
          and program["builder"] == "program_builder_cell" and program["libraries"] == program["arguments"] == []
          and type(program["concurrent"]) is bool and len(program["units"]) > 1,
          "invalid contract launcher")
    launcher, *bodies = program["units"]
    data = launcher["data"]
    same("contract startup cells", sorted([program["entry"], program["builder"]]),
          sorted(d["name"] for d in data if d["export"] and not d["writable"]))
    [cell] = [d for d in data if d["name"] == program["entry"]]
    same("contract launcher relocation", [[8, "FAI_CLOSURE_DESC"], [24, "program_entry"]], cell["relocations"])
    [entry] = [fn for fn in launcher["functions"] if fn["signature"]["name"] == "program_entry"]
    module, _, binding = subject.rpartition(".")
    runner = module + ".$check$" + binding
    prefix = "ff_" + hashlib.sha256(runner.encode()).hexdigest() + "_"
    calls = [op["call"][0] for block in entry["blocks"] for op in block["ops"]
             if isinstance(op, dict) and "call" in op and op["call"][0].startswith("ff_")]
    check(len(calls) == 1 and calls[0].startswith(prefix), "launcher invokes another contract")
    [signature] = [sig for sig in launcher["imports"] if sig["name"] == calls[0]]
    same("compiled contract entry", [signature], [fn["signature"] for unit in bodies for fn in unit["functions"]
                                                 if fn["export"] and fn["signature"]["name"] == calls[0]])


def emit(program, subject, directory):
    validate_program(program, subject)
    raw = encode(program)
    check(len(raw) < 64 << 20, "oversize contract image")
    key = hashlib.sha256(raw).hexdigest()
    path = directory / f"{key}.gz"
    if path.exists():
        check(gzip.decompress(rebuild.regular(path).read_bytes()) == raw, "stale contract image")
    else:
        path.write_bytes(gzip.compress(raw, compresslevel=1, mtime=0))
    return key


def prepare(driver, tools, data, expected, path, work):
    binary, provenance = driver
    same("contract image compiler", provenance["driver"], compiler.file_digest(binary))
    paths = []
    for index, text in enumerate(data["files"].values()):
        file = work / f"contract-{index}.fai"
        file.write_bytes(text.encode())
        paths.append(file)
    command = [binary, tools.sdk, "contracts", "-", selection(data), *paths]
    records = []
    # One large library selection can produce hundreds of independently
    # runnable images. Stream the responses and store each distinct image once.
    with tempfile.TemporaryFile(dir=work) as output:
        result = subprocess.run(command, stdout=output, stderr=subprocess.PIPE, cwd=work,
                                check=True, timeout=900)
        check(not result.stderr, f"unexpected contract compiler error: {result.stderr[:400]!r}")
        output.seek(0)
        final = None
        for line in output:
            check(final is None, "unexpected contract data after compiler status")
            row = json.loads(line)
            if "image" not in row:
                check(row.get("ok") is True and not row["diagnostics"], f"contract compilation: {str(row)[:500]}")
                final = row
                continue
            index = row["index"]
            check(type(index) is int and 0 <= index < len(data["selected"]), "invalid contract file index")
            records.append({"file": data["selected"][index], "ordinal": row["ordinal"], "kind": row["kind"],
                            "subject": row["subject"], "sha256": emit(row["image"], row["subject"], path.parent)})
        check(final is not None, "missing contract compiler status")
    rebuild.write(path, records)
    proof = {"image": compiler.file_digest(path), "contracts": len(records)}
    verify(proof, expected, path)
    return proof


def verify(record, expected, path):
    same("contract selection digest", record["image"], compiler.file_digest(rebuild.regular(path)))
    items = json.loads(path.read_bytes())
    same("contract count", len(expected), record["contracts"])
    same("original contract sites", sorted(expected), sorted((x["file"], x["ordinal"], x["kind"]) for x in items))
    seen = set()
    for item in items:
        key, subject = item["sha256"], item["subject"]
        check(re.fullmatch("[0-9a-f]{64}", key) and subject not in seen and type(item["ordinal"]) is int
              and subject == f'{Path(item["file"]).stem}.${item["kind"]}{item["ordinal"]}',
              "invalid contract image identity")
        seen.add(subject)
        file = rebuild.regular(path.parent / f"{key}.gz")
        raw = gzip.decompress(file.read_bytes())
        same("contract image bytes", key, hashlib.sha256(raw).hexdigest())
        validate_program(json.loads(raw), subject)
