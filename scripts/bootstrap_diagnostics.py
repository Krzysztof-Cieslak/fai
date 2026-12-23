"""Compare public check results on ordinary file groups captured from Rust compiler tests."""

from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile

import bootstrap_compatibility as compatibility
from bootstrap_native import check
import bootstrap_rebuild as rebuild
import compiler


GROUPS = ("fai-types", "fai-resolve", "fai-tests::cross_module", "fai-tests::fixtures",
          "fai-tests::local_inference", "fai-tests::real_world_locals")


def selection(corpus):
    """One public workspace per distinct file map. Never install an embedded origin."""
    selected = {}
    for group in GROUPS:
        for test, records in sorted(corpus[group].items()):
            if "proptest" in test or "prop_test" in test:
                continue
            for record in records:
                if record["library"] not in {"bare", "sdk"}:
                    continue
                files = dict(record["files"])
                check(len(files) == len(record["files"]) > 0, "invalid diagnostic source group")
                for path, text in files.items():
                    check(re.fullmatch(r"[A-Za-z0-9_-]+\.fai", path)
                          and isinstance(text, str) and re.search(r"^module ", text, re.M),
                          f"expected an ordinary compiler input: {path!r}")
                key = rebuild.digest(files)
                row = selected.setdefault(key, {"files": files, "origins": [], "tests": []})
                check(row["files"] == files, "duplicate diagnostic input identity")
                for field, item in (("origins", record["library"]), ("tests", f"{group}::{test}")):
                    if item not in row[field]:
                        row[field].append(item)
    check(selected, "no diagnostic programs selected")
    return selected


def stage(project, previous, files):
    for name in previous.keys() - files.keys():
        (project / name).unlink()
    for name, text in files.items():
        if previous.get(name) != text:
            compatibility.write(project / name, text)
    check({path.name: path.read_bytes().decode() for path in project.glob("*.fai")} == files,
          "diagnostic workspace and captured sources differ")


def validate(answer):
    status, reply = answer["status"], answer["reply"]
    check(type(status) is int and status in (0, 1) and type(reply.get("schemaVersion")) is int
          and reply["schemaVersion"] == 1 and reply.get("ok") is (status == 0)
          and isinstance(reply.get("diagnostics"), list), "invalid compiler check response")
    errors = False
    for issue in reply["diagnostics"]:
        check(re.fullmatch("FAI[0-9]{4}", issue["code"]) and issue["severity"] in {"error", "warning"}
              and isinstance(issue["message"], str) and issue["primary"]["file"]
              and issue["primary"]["byteEnd"] >= issue["primary"]["byteStart"] >= 0,
              "invalid located diagnostic")
        errors |= issue["severity"] == "error"
    check(errors == (status == 1), "diagnostic severity and exit status differ")


def invoke(tool, project, env):
    command = [tool, "--no-local", "--offline", "--message-format=json", "-C", project,
               "check", "--no-examples"]
    result = subprocess.run(command, cwd=project, env=env, capture_output=True, timeout=240)
    check(result.returncode in (0, 1) and not result.stderr,
          f"unexpected compiler check exit {result.returncode}: {result.stderr[:400]!r}")
    answer = {"status": result.returncode, "reply": json.loads(result.stdout)}
    validate(answer)
    return answer


def sources(sdk):
    """Resolve standard file labels from trusted SDK members, never from a diagnostic path."""
    root = sdk / "std"
    return {"<std>/" + file.relative_to(root).as_posix(): rebuild.regular(file).read_bytes().decode()
            for file in root.rglob("*.fai")}


def validate_sources(standard, fingerprints):
    for key, text in standard.items():
        check(key in fingerprints and hashlib.sha256(text.encode()).hexdigest() == fingerprints[key],
              "diagnostic source differs from the verified SDK")


def location(span, files, standard, used):
    name = span["file"]
    if name in files:
        raw = files[name].encode()
    else:
        check(name in standard, f"diagnostic names an unknown source: {name!r}")
        used.add(name)
        raw = standard[name].encode()
    start, end = span["byteStart"], span["byteEnd"]
    check(type(start) is int and type(end) is int and 0 <= start <= end <= len(raw),
          "diagnostic byte range is outside the source")
    for offset, field in ((start, "start"), (end, "end")):
        prefix = raw[:offset].decode()
        actual = {"line": prefix.count("\n") + 1, "column": len(prefix.rpartition("\n")[2]) + 1}
        check(rebuild.canonical(span[field]) == rebuild.canonical(actual),
              f"diagnostic {field} disagrees with the UTF-8 byte offset")


def verified(programs, events, standard):
    """Check whole JSON values, including diagnostic order, labels, help and suggestions."""
    check(len(events) == len(programs), "incomplete diagnostic comparison")
    codes, locations, used = Counter(), Counter(), set()
    rejected = 0
    for key, event in zip(programs, events, strict=True):
        check(event["input"] == key, "diagnostic programs reordered or repeated")
        for name in ("rust", "fai"):
            validate(event[name])
        check(rebuild.canonical(event["rust"]) == rebuild.canonical(event["fai"]),
              f"public diagnostics differ: {key} {programs[key]['tests']}")
        rejected += event["rust"]["status"]
        for issue in event["rust"]["reply"]["diagnostics"]:
            codes[issue["code"]] += 1
            location(issue["primary"], programs[key]["files"], standard, used)
            locations["primary"] += 1
            for field in ("secondary", "suggestions"):
                for item in issue[field]:
                    location(item["span"], programs[key]["files"], standard, used)
                    locations[field] += 1
    check(0 < rejected < len(events), "expected both accepted and rejected diagnostic programs")
    return {"programs": len(events), "accepted": len(events) - rejected, "rejected": rejected,
            "codes": dict(codes), "locations": dict(locations), "standard": sorted(used),
            "sources": rebuild.digest(programs), "events": rebuild.digest(events)}


def compare(clients, project, programs, path, standard):
    project.mkdir()
    clients.daemons.update((tool, project) for tool in clients.tools)
    previous = {}
    pids = None
    try:
        with path.open("xb") as log:
            for number, (key, row) in enumerate(programs.items(), 1):
                stage(project, previous, row["files"])
                previous = row["files"]
                rust, fai = [invoke(tool, project, clients.env) for tool in clients.tools]
                log.write(rebuild.canonical({"input": key, "rust": rust, "fai": fai}) + b"\n")
                if pids is None:
                    pids = clients.status(project)
                if number % 100 == 0:
                    print(f"Compared public diagnostics: {number}/{len(programs)}", flush=True)
        check(clients.status(project) == pids, "a compiler restarted during diagnostic edits")
    finally:
        clients.stop()
    return verified(programs, read_events(path), standard)


def read_events(path):
    return [json.loads(line) for line in rebuild.regular(path).read_bytes().splitlines()]


def identity(record, host, sources, executable, adapter, sdk):
    client, manifest = record["client"], record["manifest"]
    tool = rebuild.digest([host["sourceId"], sources])
    check(record["reference"] == host and manifest["hostToolBuildId"] == host["toolBuildId"]
          and manifest["compiler"] == executable and manifest["adapter"] == adapter
          and manifest["sdk"] == sdk and client["sourceId"] == manifest["sources"] == tool
          and client["target"] == manifest["target"] == host["target"]
          and client["toolBuildId"] == client["backendBuildId"] != host["toolBuildId"]
          and client["toolBuildId"] == hashlib.sha256(rebuild.canonical(manifest) + b"\n").hexdigest(),
          "different compiler in the diagnostic comparison")


def qualify(inputs, producer, target):
    import bootstrap
    import bootstrap_portable as portable

    profile = inputs.metadata["compiler"]["profile"]
    reference = bootstrap.current_compiler(profile)
    tools = bootstrap.rust_tools(profile)
    corpus = json.loads(rebuild.regular(target / "reference/cases.json").read_bytes())
    programs = selection(corpus)
    with tempfile.TemporaryDirectory(prefix="fai-check-") as tmp:
        folder = Path(tmp)
        cli, manifest = portable.assemble(producer, folder, inputs.sdk, inputs.metadata, tools, inputs.files)
        env = compatibility.environment(folder)
        builds = [json.loads(subprocess.check_output([tool, "build-info"], env=env, timeout=60))
                  for tool in (reference, cli)]
        record = {"reference": builds[0], "client": builds[1], "manifest": manifest}
        identity(record, inputs.metadata["compiler"], inputs.files, compiler.file_digest(producer),
                 compiler.file_digest(inputs.adapter), inputs.sdk.name)
        check(builds[1]["toolBuildId"] == compiler.file_digest(cli.parent.parent / "candidate.json"),
              "different installed client")
        clients = compatibility.Clients(reference, cli, env, target)
        standard = sources(inputs.sdk)
        counts = compare(clients, folder / "project", programs, target / "diagnostics.jsonl", standard)
    return {**record, "results": counts, "standard": {k: standard[k] for k in counts["standard"]}}
