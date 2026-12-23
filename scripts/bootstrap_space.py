"""Measure Fai-compiled functions through the shared runtime's uniform call boundary."""

from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

import bootstrap_intrinsics as intrinsics
from bootstrap_native import check
from bootstrap_observations import same, verify_native
import bootstrap_rebuild as rebuild
import compiler


KINDS = {"liveSpace", "backingSpace"}
# Only these storage cases call the ordinary user-source fixture. Other
# allocator tests manipulate native values or extend the embedded HTTP source.
STORAGE = (
    "record_reuse_has_bounded_slab_retention",
    "alternative_field_transfers_keep_retained_storage_bounded",
    "shared_array_copies_have_bounded_slab_retention",
    "large_buffers_release_their_mapping_each_iteration",
    "reference_free_buffers_release_their_mapping_each_iteration",
    "reserved_boxed_builders_keep_initialized_storage_bounded",
    "literal_string_loops_keep_fixed_state_storage_bounded",
    "repeated_byte_growth_releases_large_mappings",
    "full_range_byte_slices_keep_storage_bounded",
    "byte_text_round_trips_keep_fixed_storage",
    "repeated_byte_collection_releases_output_mappings",
    "empty_string_startup_keeps_retained_storage_bounded",
    "synthesized_intrinsics_keep_retained_storage_bounded",
    "repeated_full_width_string_indices_keep_storage_bounded",
    "ascii_slice_evidence_keeps_fixed_state_storage_bounded",
    "demanded_recursive_results_keep_storage_bounded",
    "concatenating_shared_fixed_chunks_keeps_storage_bounded",
    "bounded_size_churn_does_not_accumulate_storage",
)


def project(case, data):
    """Retain the numerical result and the bounds consumed by the Rust assertion."""
    n, result = case["expected"][:2]
    same("integer function input and result", [n, result], [data["input"], data["result"]])
    keys = ("peakObjects", "peakBytes", "allocations", "arrayCopies", "peakBacking", "slabs", "mapped", "system")
    check(all(type(data[k]) is int and data[k] >= 0 for k in keys), "invalid allocation observations")
    check(data["mapped"] == data["system"] == 0 and data["peakBacking"] >= data["slabs"],
          "unreleased native storage")
    if case["kind"] == "liveSpace":
        return [n, result, {"peak_objects": data["peakObjects"], "peak_bytes": data["peakBytes"],
                            "allocations": data["allocations"], "array_copies": data["arrayCopies"]}]
    check(case["kind"] == "backingSpace", "unknown storage observation")
    return [n, result, data["peakBytes"], data["peakBacking"], [data["slabs"], data["mapped"], data["system"]]]


def chunk_control(inputs, ordinary, sample):
    """The reference guard requires a nonzero peak for the seven input cons cells."""
    same("chunk fold cases", [("chunks", 8), ("chunks", 4096)],
         [(case["name"], case["expected"][0]) for case in inputs])
    check(ordinary["queryAssertions"] is False, "unexpected default chunk assertion outcome")
    for case, default, control in zip(inputs, ordinary["observations"], sample["observations"], strict=True):
        check(case["kind"] == "liveSpace", "expected a live storage measurement")
        measured = default["evidence"]["answer"]
        dynamic = control["evidence"]["answer"]
        same("chunk fold output", case["expected"][:2], measured[:2])
        same("permanent chunks", {"peak_objects": 0, "peak_bytes": 0, "allocations": 0, "array_copies": 0},
             measured[2])
        same("dynamic chunks", case["expected"], dynamic)
        same("input cons cells", {"peak_objects": 7, "peak_bytes": 168, "allocations": 7, "array_copies": 0},
             dynamic[2])


def symbol(name):
    return "ff_" + hashlib.sha256(name.encode()).hexdigest() + "_closure"


def select(row, name, inspected):
    """Match the actual AOT and JIT instructions before measuring the exported closure."""
    same("public measurement type", "Int -> Int", inspected["bindings"][name]["type"])
    jit = row["image"]
    check(row["ok"] and jit["version"] == 1 and not jit["arguments"] and not jit["libraries"]
          and not jit["concurrent"] and row["units"] == sorted(set(row["units"])),
          "unexpected measurement image")
    units = dict(zip(row["units"], jit["units"], strict=True))
    check(name in units and "$launcher" in units, "missing measured function or launcher")
    expected = deepcopy(inspected["batch"])
    check(expected["settings"]["pic"], "expected ordinary AOT relocations")
    expected["settings"]["pic"] = False
    same("measured instruction batch", expected, units[name])
    cells = [item for item in expected["data"] if item["name"] == symbol(name) and item["export"]]
    check(len(cells) == 1 and not cells[0]["writable"], "missing immutable uniform closure")


class Worker:
    """Compile one image per fixture and start each observation in a fresh test process."""

    def __init__(self, root, tools, folder):
        profile = json.loads((tools.sdk / "manifest.json").read_bytes())["compiler"]["profile"]
        self.adapter = intrinsics.adapter_tests(root, profile)
        self.identity = compiler.file_digest(self.adapter)
        self.folder = folder
        self.images = {}
        self.proofs = {}

    def observe(self, session, case, paths, request):
        [(label, text)] = case["files"]
        check(case["library"] == "sdk" and label == case["focus"] and len(paths) == 1,
              "measurements require one ordinary source")
        group = re.match(r"module ([A-Z][a-zA-Z0-9]*)\n", text)
        check(group and re.fullmatch("[a-z][a-zA-Z0-9]*", case["name"]), "invalid measurement name")
        name = f"{group[1]}.{case['name']}"
        source = hashlib.sha256(text.encode()).hexdigest()
        process = session.process("default")
        session.last = None
        if source not in self.images:
            row = request(process, "inspect-image", paths)
            same("checked measurement source", [], row["diagnostics"])
            path = self.folder / f"image-{source}.json"
            path.write_bytes(intrinsics.encode(row["image"]))
            self.images[source] = row, path, compiler.file_digest(path)
        row, path, digest = self.images[source]
        key = source, name
        if key not in self.proofs:
            inspected = request(process, "inspect", [name, *paths])
            select(row, name, inspected)
            self.proofs[key] = verify_native(name, inspected, session.tools, session.oracle, self.folder)
        count = case["expected"][0]
        check(type(count) is int and count > 0, "invalid iteration count")
        env = {**os.environ, "FAI_TEST_MEASURE_IMAGE": str(path.resolve(strict=True)),
               "FAI_TEST_MEASURE_CLOSURE": symbol(name), "FAI_TEST_MEASURE_INPUT": str(count)}
        test = "jit::measurements::uniform_integer_call_releases_live_and_retained_storage"
        run = subprocess.run([self.adapter, "--exact", test, "--nocapture"], env=env,
                             capture_output=True, stdin=subprocess.DEVNULL, timeout=180)
        check(run.returncode == 0 and b"1 passed; 0 failed;" in run.stdout,
              f"measurement failed for {name}: {run.stderr[:400]!r}")
        marker = b"FAI_TEST_MEASURE_RESULT:"
        [data] = [json.loads(line.partition(marker)[2]) for line in run.stdout.splitlines() if marker in line]
        check(compiler.file_digest(path) == digest and compiler.file_digest(self.adapter) == self.identity,
              "measurement input changed")
        return {case["kind"]: 1}, {"answer": project(case, data), "counters": data, "image": digest,
                                   "closure": symbol(name), "adapterTest": self.identity, **self.proofs[key]}
