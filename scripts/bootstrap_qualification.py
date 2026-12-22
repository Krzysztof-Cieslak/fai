"""Serial, independently repeatable checks of an authenticated compiler rebuild."""

import json
from pathlib import Path
import tempfile

import bootstrap_measure as measure
from bootstrap_native import check
import bootstrap_rebuild as rebuild
import bootstrap_services as services
import bootstrap_verify as verify
import compiler


PARTS = ("programs", "refusals", "mutations", "ownership", "controls", "space",
         "edits", "tests", "suites")


def read(path):
    return json.loads(rebuild.regular(path).read_bytes())


def inputs_for(root, report, part, oracle):
    """Do not carry observations across changes to their sources or tools."""
    sources = {"rebuild": rebuild.digest(report)}
    scripts = ["bootstrap", "bootstrap_rebuild", "bootstrap_sandbox", "bootstrap_native",
               "bootstrap_scalar", "bootstrap_services", "bootstrap_qualification", "bootstrap_measure"]
    if part in {"programs", "refusals", "mutations", "suites"}:
        scripts.extend(["bootstrap_verify", "bootstrap_data"])
    sources["tools"] = {name: compiler.file_digest(root / "scripts" / f"{name}.py") for name in scripts}
    if part in {"suites", "tests"}:
        sources["tests"] = rebuild.inventory(root / "compiler/tests")
    if part == "suites":
        sources["bench"] = rebuild.inventory(root / "compiler/bench")
        sources["metadata"] = {p: compiler.file_digest(root / "compiler" / p)
                               for p in ("fai.toml", "fai.lock")}
    if part == "programs":
        sources["fixtures"] = rebuild.inventory(root / "bootstrap/fixtures/qualification")
    if part == "ownership":
        sources["oracle"] = compiler.file_digest(oracle)
    if part in {"edits", "tests", "controls", "space"}:
        sources["machine"] = measure.machine_info()
    return sources


def execute(part, root, out, folder, seed, inputs, binaries, baseline, oracle):
    target = folder / "observations"
    compiler_two = binaries["two"]
    if part == "programs":
        return verify.programs(root, seed, inputs, binaries, target)
    if part == "refusals":
        return verify.invalid_inputs(seed, inputs, compiler_two, target)
    if part == "mutations":
        return verify.mutations(seed, inputs, binaries, baseline, target)
    if part == "suites":
        return verify.suites(root, seed, inputs, binaries, target)
    if part == "ownership":
        files = [inputs.sources / name for name in sorted(inputs.files)]
        row = read(inputs.sources.parent / "two/build/stdout.json")
        checked = set(row["signatures"])
        answers = {}
        for key, binary in binaries.items():
            tools = measure.workspace_tools(inputs, binary)
            audit = services.audit(tools, oracle, files, checked)
            check(audit["definitions"] == len(checked) + len(audit["generated"]),
                  f"unexpected ownership coverage in {key}")
            answers[key] = audit
            check(answers["one"] == audit, "different ownership verifier coverage")
        return answers
    if part == "controls":
        return measure.controls(root, out, inputs, binaries, baseline, target)
    if part == "space":
        return measure.space(inputs, compiler_two, target)
    check(part in {"edits", "tests"}, f"unknown qualification check: {part}")
    runtime, runtime_info = measure.timing_runtime(root, out, inputs)
    timing = folder / "compiler"
    identity = measure.relink(inputs, inputs.sources.parent / "two", baseline, runtime, timing)
    if part == "edits":
        rows = measure.replay_builds(inputs, timing, target)
    else:
        rows = measure.replay_tests(root, inputs, timing, target)
    return {"observations": rows, "runtime": runtime_info, "compiler": identity}


def completed(path, part, expected):
    record = read(path)
    check(record["schemaVersion"] == 1 and record["part"] == part and record["inputs"] == expected,
          f"stale qualification inputs: {part}")
    folder = path.parent / record["directory"]
    check(folder.parent == path.parent and folder.resolve(strict=True) == folder,
          f"invalid {part} evidence directory")
    check(rebuild.inventory(folder) == record["files"], f"incomplete or modified {part} evidence")
    return read(folder / "result.json")


def run(root, out, report, profile, part, seed, inputs, binaries, baseline, oracle):
    """Publish each successful observation separately; a summary needs all of them."""
    evidence = inputs.sources.parent / "qualification"
    evidence.mkdir(exist_ok=True)
    selected = PARTS if part in (None, "summary") else [part]
    index = {}
    for name in selected:
        destination = evidence / (name + ".json")
        expected = inputs_for(root, report, name, oracle)
        if part != "summary":
            directory = Path(tempfile.mkdtemp(dir=evidence, prefix=name + "-"))
            print(f"Checking {name}: {directory}", flush=True)
            inputs.verify()
            result = execute(name, root, out, directory, seed, inputs, binaries, baseline, oracle)
            inputs.verify()
            check(inputs_for(root, report, name, oracle) == expected, f"{name} inputs changed")
            rebuild.write(directory / "result.json", result)
            record = {"schemaVersion": 1, "part": name, "inputs": expected,
                      "directory": directory.name, "files": rebuild.inventory(directory)}
            temporary = destination.with_suffix(".tmp")
            rebuild.write(temporary, record)
            temporary.replace(destination)
        completed(destination, name, expected)
        index[name] = compiler.file_digest(destination)
        print(f"Verified {destination}", flush=True)
    if set(index) == set(PARTS):
        summary = {"schemaVersion": 1, "rebuild": rebuild.digest(report),
                   "directory": report["directory"], "checks": index}
        path = out / "reports" / f"qualification-{profile}.json"
        rebuild.write(path, summary)
        print(path)
