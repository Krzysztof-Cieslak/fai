"""Compare tests of private native primitives using a fixed, separate Fai driver."""

from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

import bootstrap_observations as obs
import bootstrap_origins as origins
import bootstrap_rejections as rejections
from bootstrap_native import check
import bootstrap_rebuild as rebuild
import bootstrap_services as services
import compiler


def digest(source):
    return hashlib.sha256(source.encode()).hexdigest()


def key(case):
    """Only match literals. The test compiler receives no source argument."""
    [(file, text)] = case["files"]
    check(case["library"] == "fixture" and file == case["focus"] == "M.fai"
          and text.startswith("module M\n") and case["kind"] in {"execute", "instructions"}
          and (case["name"] == "main") == (case["kind"] == "execute"),
          "invalid intrinsic fixture identity")
    if case["kind"] == "instructions":
        check(case["expected"][1:] == [False, False], "unexpected intrinsic test settings")
    compiled = "module TextCells" + text[len("module M"):]
    return digest(text), digest(compiled), case["name"]


def agree(row):
    """Check the two encodings differ only by relocation mode and startup visibility."""
    aot, jit = row["aot"], row["jit"]
    names = list(aot)
    check(names and names[0] == "$launcher" and names == sorted(names)
          and jit["version"] == 1 and not jit["arguments"] and not jit["libraries"],
          "invalid intrinsic fixture image")
    startup = {jit["entry"], jit["builder"]}
    check(startup == {"program_entry_cell", "program_builder_cell"}, "invalid JIT entry points")
    for name, unit in zip(names, jit["units"], strict=True):
        expected = deepcopy(aot[name])
        check(expected["settings"]["pic"] is True, "missing AOT relocation mode")
        expected["settings"]["pic"] = False
        if name == "$launcher":
            for item in expected["data"]:
                if item["name"] in startup:
                    item["export"] = True
            concurrent = any(sig["name"] == "fai_run_main_concurrent" for sig in expected["imports"])
            obs.same("launcher scheduling", concurrent, jit["concurrent"])
        obs.same("JIT and AOT instructions " + name, expected, unit)


def encode(unit):
    return json.dumps(unit, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode()


def emit(tools, units, directory):
    """Submit checked Fai batches once per distinct encoded object."""
    objects, fresh = [], []
    seen = set()
    for unit in units:
        payload = encode(unit)
        sha = hashlib.sha256(payload).hexdigest()
        check(sha not in seen, "duplicate native unit")
        seen.add(sha)
        batch, obj = directory / f"{sha}.json", directory / f"{sha}.o"
        if not obj.exists():
            batch.write_bytes(payload)
            fresh.append((batch, obj))
        else:
            check(batch.read_bytes() == payload, "cached object has a different instruction request")
        objects.append(obj)
    for start in range(0, len(fresh), 32):
        group = fresh[start:start + 32]
        pairs = [file for pair in group for file in pair]
        replies = subprocess.check_output([tools.adapter, "--many", *pairs], timeout=180)
        for (batch, obj), reply in zip(group, replies.splitlines(), strict=True):
            answer = json.loads(reply)
            check(answer["ok"] and answer["version"] == 1 and answer["inputBytes"] == batch.stat().st_size
                  and answer["objectBytes"] == obj.stat().st_size > 0, "invalid intrinsic object")
    return objects


def execute(case, row, tools, directory):
    agree(row)
    expected = case["expected"][:2]
    image = directory / "worker.json"
    image.write_bytes(encode(row["jit"]))
    jit = subprocess.run([tools.adapter, "--jit", image], capture_output=True, timeout=120)
    obs.same("intrinsic JIT", [*expected, ""], [jit.returncode, jit.stdout.decode(), jit.stderr.decode()])
    objects = emit(tools, row["aot"].values(), directory)
    program = directory / "program"
    libraries = tools.sdk / "lib"
    subprocess.run([tools.linker, *objects, libraries / "libfai_runtime.a", "-o", program,
                    "-Wl,--gc-sections", f"-L{libraries}", *tools.flags], check=True, timeout=120)
    output, usage = services.execute(program)
    obs.same("intrinsic AOT", expected, [0, output.decode()])
    counters = usage["counters"]
    return {"execution": [0, output.decode(), counters["allocations"], counters["closureAllocations"],
                          counters["partialAllocations"]],
            "worker": compiler.file_digest(image), "program": compiler.file_digest(program),
            "objects": {file.stem: compiler.file_digest(file) for file in objects}}


def coff_case(case):
    return (case["library"] == "object" and case["kind"] == "nativeObject" and case.get("query")
            and case["files"] == [["target", "aarch64-pc-windows-msvc"]] and case["focus"] == "target"
            and case["name"] == "entry")


def adapter_tests(root, profile):
    check(profile in compiler.PROFILES, "unknown adapter build profile")
    args = ["cargo", "test", "--locked", "--profile", profile, "-p", "fai-clif-adapter",
            "--lib", "--no-run", "--message-format=json-render-diagnostics"]
    built = subprocess.check_output(args, cwd=root, timeout=3600)
    [binary] = [Path(item["executable"]) for item in map(json.loads, built.splitlines())
                if item["reason"] == "compiler-artifact" and item.get("executable")
                and item["target"]["name"] == "fai_clif_adapter"]
    return binary


def coff(root, request, directory, profile):
    """Emit the exact Fai request with the adapter test's ARM64 backend on Linux."""
    path = directory / "addresses.json"
    path.write_bytes(encode(request))
    binary = adapter_tests(root, profile)
    test = "emit::tests::arm64_coff_uses_absolute_local_and_imported_symbol_slots"
    raw = subprocess.check_output([binary, "--exact", test, "--nocapture"], cwd=root,
                                  env={**os.environ, "FAI_TEST_COFF_REQUEST": str(path.resolve())},
                                  timeout=120)
    marker = b"FAI_TEST_COFF_OBJECT:"
    [data] = [json.loads(line.partition(marker)[2]) for line in raw.splitlines() if marker in line]
    check(len(data) >= 20 and bytes(data[:2]) == b"\x64\xaa", "expected an ARM64 COFF file")
    return {"answer": data, "request": request, "adapterTest": compiler.file_digest(binary),
            "object": hashlib.sha256(bytes(data)).hexdigest()}


def prepare(root, tools, corpus, destination):
    """Run only the compiled-in examples, then match their exact source and entry point."""
    requested = {key(case) for group in corpus.values() for cases in group.values() for case in cases
                 if case["library"] == "fixture"}
    objects = [case for group in corpus.values() for cases in group.values() for case in cases
               if case["kind"] == "nativeObject"]
    origin_inputs = {rebuild.digest(origins.identify(case)[0])
                      for group in corpus.values() for cases in group.values() for case in cases
                      if case["library"] == "origin"}
    invalid = {rejections.key(case) for group in corpus.values() for cases in group.values()
               for case in cases if case["kind"] == "rejection"}
    if not requested and not objects and not origin_inputs and not invalid:
        return {}, None, {}, {}
    check(not objects or (len(objects) == 1 and coff_case(objects[0])), "unknown object case")
    fixtures = root / "bootstrap/fixtures/intrinsics"
    sources = [fixtures / "IntrinsicChecks.fai", fixtures / "IntrinsicSources.fai", fixtures / "OriginSources.fai",
               root / "compiler/tests/NativeTargetTests.fai", root / "compiler/tests/RejectedLoweringTests.fai",
               *services.compiler_files(root)[1:]]
    inventory = {str(p.relative_to(root)): compiler.file_digest(p) for p in sources}
    destination.mkdir()
    inputs = {"inputs": rebuild.digest(inventory), "candidate": compiler.file_digest(tools.candidate)}
    with tempfile.TemporaryDirectory(dir=destination) as tmp:
        folder = Path(tmp)
        # This executable includes the compiler itself and several thousand objects.
        built, _ = services.build(tools, folder / "driver", sources, timeout=900)
        program = Path(built["program"])
        inputs["fixtureCompiler"] = compiler.file_digest(program)
        results = {}
        with (folder / "rows").open("w+b") as stream:
            subprocess.run([program, tools.sdk], stdout=stream, check=True, timeout=600)
            stream.seek(0)
            header = json.loads(stream.readline())
            check(header.keys() == {"coff", "origins", "rejected"}, "incomplete fixture driver reply")
            rejected = rejections.index(header["rejected"])
            check(invalid <= rejected.keys(), "unrecognized rejected source")
            inputs["rejected"] = {name: rebuild.digest(row) for name, row in rejected.items()}
            origin_rows = origins.index(header["origins"])
            check(origin_inputs <= origin_rows.keys(), "unrecognized synthetic module contents")
            inputs["origins"] = sorted(origin_rows)
            if objects:
                sdk = json.loads((tools.sdk / "manifest.json").read_bytes())
                inputs["coff"] = coff(root, header["coff"], folder, sdk["compiler"]["profile"])
            for line in stream:
                row = json.loads(line)
                check("error" not in row, str(row.get("error")))
                identity = row["source"], row["compiled"], row["subject"]
                check(identity not in results, f"duplicate intrinsic fixture: {identity}")
                observation = row["observation"]
                check(observation.get("ok"), f"invalid built-in fixture: {str(observation)[:500]}")
                results[identity] = observation
    check(requested <= results.keys(), f"unknown intrinsic fixture: {requested - results.keys()}")
    inputs["sources"] = sorted(results)
    return results, inputs, origin_rows, rejected
