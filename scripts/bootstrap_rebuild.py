"""Freeze compiler inputs and compare isolated builds at every native boundary."""

from collections import Counter
from dataclasses import dataclass, replace
import gzip
import hashlib
import json
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import tempfile
import time

from bootstrap_native import check, tool_identity
import bootstrap_ownership as ownership
import bootstrap_sandbox as isolation
import bootstrap_scalar as scalar
import bootstrap_services as services
import compiler


def canonical(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False, sort_keys=True,
                      separators=(",", ":")).encode()


def digest(value):
    return hashlib.sha256(canonical(value)).hexdigest()


def write(path, value):
    path.write_bytes(canonical(value) + b"\n")


def regular(path):
    check(not path.is_symlink() and path.is_file(), f"missing or non-regular input: {path}")
    return path


def inventory(directory):
    entries = {}
    for p in sorted(directory.rglob("*")):
        check(not p.is_symlink(), f"unexpected symlink in frozen input: {p}")
        if not p.is_dir():
            entries[p.relative_to(directory).as_posix()] = compiler.file_digest(regular(p))
    return entries


def copy_sources(root, destination):
    """Build the source group from explicit ordinary Fai files only."""
    files = services.compiler_files(root)
    expected = {p.relative_to(root / "compiler/src").as_posix() for p in files}
    selected = subprocess.check_output(["git", "ls-files", "-z", "--", "compiler/src/*.fai"],
                                       cwd=root).decode().split("\0")
    tracked = {p.removeprefix("compiler/src/") for p in selected if p}
    check(expected == tracked, f"compiler source inventory differs from Git: {expected ^ tracked}")
    isolation.ensure_empty(destination)
    for file in files:
        relative = file.relative_to(root / "compiler/src")
        target = destination / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(regular(file), target)
    return inventory(destination)


def source_args(sources):
    check("Main.fai" in sources, "missing compiler entry")
    return ["/src/Main.fai", *["/src/" + name for name in sorted(sources) if name != "Main.fai"]]


def stage_one(root, folder, seed, manifest, sources):
    """Use the verified seed with an empty cache and a frozen private package."""
    isolation.ensure_empty(folder)
    check(compiler.file_digest(seed) == manifest["sha256"], "seed changed before the build")
    project = folder / "compiler"
    shutil.copytree(sources, project / "src")
    for name in ("fai.toml", "fai.lock"):
        shutil.copyfile(regular(root / "compiler" / name), project / name)
    # All declared bins must exist even though only the compiler is selected.
    for name in ("bench", "tests"):
        for p in sorted((root / "compiler" / name).rglob("*.fai")):
            target = project / p.relative_to(root / "compiler")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(regular(p), target)
    inputs = inventory(project)
    executable = folder / "compiler-1"
    cache = folder / "seed-cache"
    isolation.ensure_empty(cache)
    env = {**isolation.ENVIRONMENT, "FAI_CACHE_DIR": str(cache), "HOME": str(folder)}
    args = [str(seed), "--no-daemon", "--no-local", "--frozen", "-C", str(project),
            "build", "--bin", "fai-boot", "--out", str(executable)]
    start = time.perf_counter_ns()
    result = subprocess.run(args, env=env, cwd=folder, check=True, capture_output=True, timeout=900)
    elapsed = time.perf_counter_ns() - start
    check(not result.stderr and executable.is_file(), f"seed failed: {result.stderr[:500]!r}")
    check(compiler.file_digest(seed) == manifest["sha256"], "seed changed during the build")
    check(inventory(project / "src") == inventory(sources), "seed build modified compiler sources")
    report = {"inputs": inputs, "producer": manifest, "binary": compiler.file_digest(executable),
              "command": args, "elapsedNs": elapsed, "stdout": result.stdout.decode()}
    write(folder / "generation.json", report)
    return executable, report


def safe_file(directory, path):
    """Translate only sandbox output paths, rejecting aliases and path escapes."""
    name = PurePosixPath(path)
    check(name.is_relative_to("/out") and ".." not in name.parts and str(name) == path,
          f"invalid sandbox output path {path!r}")
    host = directory / name.relative_to("/out")
    check(host.resolve(strict=True) == host, f"output traverses a symlink: {path}")
    return regular(host)


def identify_object(directory, item, identity):
    check(not item["hit"] and not item["memory"], f"unexpected cache hit: {item['name']}")
    obj = safe_file(directory, item["object"])
    batch = regular(obj.with_name("batch.json"))
    instructions = batch.read_bytes()
    data = json.loads(instructions)
    check(data["version"] == 1 and data["target"] == "x86_64-unknown-linux-gnu"
          and data["settings"] == {"optLevel": "speed", "pic": True},
          "inconsistent instruction settings")
    key = hashlib.sha256(b'["fai-object-v1","' + identity.encode() + b'",' +
                         instructions + b"]").hexdigest()
    check(item["key"] == key, f"{item['name']}: object identity did not cover the exact batch")
    raw = obj.read_bytes()
    check(len(raw) >= 64 and raw.startswith(b"\x7fELF\x02\x01") and
          raw[16:20] == b"\x01\x00\x3e\x00", f"{item['name']}: missing x86-64 relocatable object")
    response = json.loads(item["adapter"])
    check(response["version"] == 1 and response["ok"] and response["inputBytes"] == len(instructions)
          and response["objectBytes"] == len(raw), "inconsistent adapter response")
    cache = regular(directory.parent / "cache" / key).read_bytes()
    check(cache == hashlib.sha256(key.encode() + raw).digest() + raw, "corrupt cached object")
    return {"instructions": hashlib.sha256(instructions).hexdigest(),
            "object": hashlib.sha256(raw).hexdigest(), "objectBytes": len(raw),
            "abi": data["functions"][0]["signature"], "exports": response["symbols"]}


def artifacts(folder, row, trace, identity, linker, sdk, *, sandbox=None):
    directory = folder / "out"
    check(row["ok"] and not row["diagnostics"] and row["objects"] and row["program"],
          f"compiler failed: {row.get('error', row.get('diagnostics', [])[:3])}")
    names = [item["name"] for item in row["objects"]]
    check(names == sorted(set(names)), "unordered or repeated linked definition")
    check({"Main.main", "Main.runtime", "$launcher"} <= set(names), "missing startup objects")
    check(row["signatures"].keys() == row["locals"].keys(), "incomplete semantic observations")
    expected_tools = Counter(["/host/compiler", sandbox or str(isolation.command("bwrap")), *linker.executables])
    expected_tools["/host/adapter"] = (len(names) + 31) // 32
    check(Counter(trace["tools"]) == expected_tools, "execution trace differs from native batches")
    objects = {item["name"]: identify_object(directory, item, identity) for item in row["objects"]}
    paths = [item["object"] for item in row["objects"]]
    check(paths == [f"/out/work/0/{i}/result.o" for i in range(len(paths))]
          and row["program"] == "/out/work/0/program", "incorrect artifact names or order")
    invocations = []
    for i in range(0, len(paths), 32):
        batch = ["--many"]
        for name in paths[i:i + 32]:
            batch.extend([str(PurePosixPath(name).with_name("batch.json")), name])
        invocations.append(batch[1:] if len(batch) == 3 else batch)
    check(sorted(isolation.requests(folder / "trace", "/host/adapter")) == sorted(invocations),
          "adapter input and output pairs differ from compiler report")
    link = [*paths, "/sdk/lib/libfai_runtime.a", "-o", row["program"], "-Wl,--gc-sections",
            "-L/sdk/lib", *sdk["nativeFlags"], "-Wl,-Map=/out/link.map"]
    check(isolation.requests(folder / "trace", "/usr/bin/cc") == [link],
          "unexpected linker flags or object order")
    linked = isolation.linked_inputs(directory / "link.map", paths, linker, sdk)
    executable = safe_file(directory, row["program"])
    native_inputs = {**linker.hashes, **{"/sdk/" + path: sha for path, sha in sdk["files"].items()},
                     **{item["object"]: objects[item["name"]]["object"] for item in row["objects"]}}
    return executable, {
        "signatures": digest(row["signatures"]), "locals": digest(row["locals"]),
        "diagnostics": row["diagnostics"], "work": digest(row["work"]),
        "objects": objects, "linkedInputs": [[path, native_inputs[path]] for path in linked],
        "executable": compiler.file_digest(executable),
    }


def validate_view(name, value):
    check(value["signature"] and value["types"], f"{name}: incomplete type view")
    for field in ("terms", "locals"):
        entries = value[field]
        check([i for i, _ in entries] == sorted({i for i, _ in entries})
              and all(0 <= index < len(value["types"]) for _, index in entries),
              f"{name}: unknown type reference or repeated slot")


def validate_core(name, row, expected):
    typed, owned = row["typed"], row["owned"]
    check(".".join(owned["id"]) == name and owned["entry"]["blocks"],
          f"{name}: invalid owned definition")
    check(row["instructions"] == expected[name]["instructions"],
          f"{name}: snapshot differs from actual emitted instructions")
    if "$loop$" in name:
        check(".".join(typed["generatedBy"]) == name.rsplit("$loop$", 1)[0]
              and ".".join(typed["generatedBy"]) in expected, f"{name}: orphaned loop")
    else:
        check(".".join(typed["id"]) == name and typed["root"] in dict(typed["nodes"]),
              f"{name}: invalid typed definition")
        validate_view(name, typed["source"])
        if typed["physical"] != "same":
            validate_view(name, typed["physical"])
        physical = typed["source"] if typed["physical"] == "same" else typed["physical"]
        ownership.check_parameters(physical, owned["entry"])
    functions = [owned["entry"], *(fn for _, fn in owned["lambdas"])]
    calls = {tuple(key): value for key, value in owned["calls"]}
    projections = [ownership.project(fn, calls) for fn in functions]
    check(all(not fn["counts"] for fn in functions[1:]),
          f"{name}: a uniform lifted entry inherited its parent's physical type")
    shape = owned["entry"]["signature"]
    check(len(shape["borrowed"]) == len(shape["arguments"]), f"{name}: incomplete call layout")
    return {"typed": digest(typed), "owned": digest(owned),
            "moving": bool(ownership.slot_operations(owned["entry"])),
            "privateArrays": sorted(ownership.exclusive_calls(owned["entry"])),
            "representations": digest([owned["entry"]["registers"], owned["entry"]["counts"],
                                       owned["calls"], shape]),
            "projection": digest(projections),
            "blocks": len(owned["entry"]["blocks"]) +
                      sum(len(fn["blocks"]) for _, fn in owned["lambdas"])}


def inspect_snapshot(stream, expected):
    """Reconstruct each ownership projection and hash the original bytes in one pass."""
    checksum = hashlib.sha256()
    records = {}
    first = stream.readline()
    checksum.update(first)
    header = json.loads(first)
    check(header.get("ok") and header.get("schemaVersion") == 1
          and header["count"] == len(expected) - 1
          and header["launcher"] == expected["$launcher"]["instructions"],
          "snapshot header differs from linked definitions")
    for line in stream:
        checksum.update(line)
        row = json.loads(line)
        name = row.get("name")
        check(name in expected and name != "$launcher" and name not in records,
              f"unknown or repeated snapshot definition: {name}")
        records[name] = validate_core(name, row, expected)
    check(list(records) == sorted(set(expected) - {"$launcher"}), "incomplete or unordered snapshot")
    for name, record in records.items():
        if record["moving"]:
            owner, delimiter, _ = name.rpartition("$loop$")
            check(delimiter and name in records[owner]["privateArrays"],
                  f"{name}: missing unique array input at the generating call")
    return {"sha256": checksum.hexdigest(), "definitions": records}


def snapshot(path, expected):
    """Retain the exact serialized stream, including binder sharing and ownership order."""
    with path.open("rb") as stream:
        record = inspect_snapshot(stream, expected)
    with path.with_suffix(".jsonl.gz").open("wb") as output:
        with path.open("rb") as source, gzip.GzipFile(fileobj=output, filename="", mode="wb",
                                                     compresslevel=3, mtime=0) as compressed:
            shutil.copyfileobj(source, compressed)
    path.unlink()
    return record


def same_build(left, right):
    """Only producer-dependent keys, external trace paths and timings may differ."""
    for field in ("sources", "sdk", "adapter", "linker", "mode"):
        check(left[field] == right[field], f"rebuild input differs: {field}")
    a, b = left["output"], right["output"]
    for field in ("signatures", "locals", "diagnostics", "work"):
        check(a[field] == b[field], f"compiler observation differs: {field}")
    check(a["objects"].keys() == b["objects"].keys(), "reachable definitions differ")
    for name, item in a["objects"].items():
        for key in ("instructions", "object", "objectBytes", "abi", "exports"):
            check(item[key] == b["objects"][name][key], f"{name}: {key} differs")
    check(a["linkedInputs"] == b["linkedInputs"], "ordered link inputs differ")
    check(a["executable"] == b["executable"], "linked compiler bytes differ")
    check(left["snapshot"] == right["snapshot"], "typed or ownership snapshot differs")


@dataclass(frozen=True)
class Inputs:
    sources: Path
    files: dict
    sdk: Path
    metadata: dict
    adapter: Path
    linker: isolation.Linker

    def verify(self):
        check(inventory(self.sources) == self.files, "compiler inputs changed during rebuild")
        sdk = inventory(self.sdk)
        check(sdk.pop("manifest.json") == self.sdk.name and sdk == self.metadata["files"],
              "runtime kit changed during rebuild")
        self.linker.verify()

    def toolchain(self, producer):
        return isolation.Sandbox(producer, self.adapter, self.sdk, self.sources, self.linker)

    def command(self, identity, mode="default"):
        return ["program", "build", mode, "/host/adapter", identity, "/cache", "/out/work",
                "/usr/bin/cc", "/sdk", *self.metadata["nativeFlags"], "-Wl,-Map=/out/link.map",
                "--", *source_args(self.files)]

    def build(self, producer, folder, mode="default", *, detailed=True):
        self.verify()
        isolation.ensure_empty(folder)
        tools, identity = tool_identity(producer, self.adapter, self.sdk)
        args = self.command(identity, mode)
        isolated = self.toolchain(producer)
        row, trace = isolated.execute(folder / "build", args)
        return self.inspect(producer, folder, mode, detailed, tools, identity, row, trace)

    def inspect(self, producer, folder, mode, detailed, tools, identity, row, trace):
        """Preserve a completed native build independently of the IR traversal."""
        check("error" not in row, f"isolated build failed: {row.get('error')}")
        check(trace["args"] == self.command(identity, mode) and
              isolation.requests(folder / "build/trace", "/host/compiler") == [trace["args"]],
              "compiler build arguments changed")
        executable, contents = artifacts(folder / "build", row, trace, identity,
                                         self.linker, self.metadata)
        report = {"sources": self.files, "sdk": self.sdk.name, "adapter": tools["adapter"],
                  "linker": self.linker.hashes, "mode": mode, "producer": tools["compiler"],
                  "identity": identity, "output": contents, "trace": trace,
                  "transport": scalar.transport(row)}
        write(folder / "native.json", report)
        if detailed:
            request = ["program", "snapshot", mode, "/sdk", *source_args(self.files)]
            _, history = self.toolchain(producer).execute(folder / "core", request, stream=True)
            check(len(history["tools"]) == 2, "unexpected subprocess producing compiler IR")
            report["snapshotTrace"] = history
            report["snapshot"] = snapshot(folder / "core/stdout.json", contents["objects"])
        self.verify()
        check(tool_identity(producer, self.adapter, self.sdk) == (tools, identity),
              "producer or adapter changed during the build")
        write(folder / "generation.json", report)
        return executable, report

    def edited(self, folder, name, before, after):
        """Change one source byte sequence without exposing the original tree."""
        shutil.copytree(self.sources, folder)
        file = regular(folder / name)
        content = file.read_bytes()
        check(before != after and content.count(before) == 1, f"ambiguous source edit in {name}")
        file.write_bytes(content.replace(before, after))
        files = inventory(folder)
        check({k for k in self.files if self.files[k] != files[k]} == {name},
              "mutation changed unrelated files")
        return replace(self, sources=folder, files=files)


def isolated_copy(inputs, folder):
    """Copy the declared read-only inputs. No build ever mounts its predecessor's directory."""
    isolation.ensure_empty(folder)
    sources = folder / "sources"
    kit = folder / inputs.sdk.name
    adapter = folder / "adapter"
    shutil.copytree(inputs.sources, sources)
    shutil.copytree(inputs.sdk, kit)
    shutil.copy2(inputs.adapter, adapter)
    isolated = replace(inputs, sources=sources, sdk=kit, adapter=adapter)
    isolated.verify()
    check(compiler.file_digest(adapter) == compiler.file_digest(inputs.adapter),
          "isolated adapter differs from the authorized executable")
    return isolated


def generation(inputs, prior, folder):
    with tempfile.TemporaryDirectory(dir=folder.parent) as tmp:
        isolated = isolated_copy(inputs, Path(tmp))
        producer = Path(tmp) / "compiler"
        shutil.copy2(regular(prior), producer)
        check(compiler.file_digest(producer) == compiler.file_digest(prior),
              "wrong producer in isolated root")
        return isolated.build(producer, folder)


def history(root):
    return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()


def new_run(out, label):
    directory = out / label
    directory.mkdir(exist_ok=True, parents=True)
    return Path(tempfile.mkdtemp(dir=directory, prefix="run-")).resolve()


def create(root, out, seed, manifest, adapter, sdk, metadata, linker):
    folder = new_run(out, "rebuilds")
    print(f"Retaining compiler inputs and native artifacts under {folder}", flush=True)
    sources = folder / "sources"
    files = copy_sources(root, sources)
    first, one = stage_one(root, folder / "one", seed, manifest, sources)
    local_adapter = folder / "adapter"
    shutil.copy2(regular(adapter), local_adapter)
    native = isolation.Linker.inspect(root, linker["path"], first, local_adapter, sdk,
                                      metadata["nativeFlags"])
    inputs = Inputs(sources, files, sdk, metadata, local_adapter, native)
    inputs.verify()
    description = {
        "schemaVersion": 1, "sourceRevision": history(root), "directory": folder.name,
        "seed": manifest, "sources": files, "sdk": sdk.name, "nativeFlags": metadata["nativeFlags"],
        "adapter": compiler.file_digest(local_adapter), "linker": linker,
        "hostInputs": native.hashes, "environment": isolation.ENVIRONMENT,
        "supervision": isolation.fingerprint({name: isolation.command(name)
                                              for name in ("bwrap", "strace", "ldd")}),
    }
    write(folder / "inputs.json", description)
    print(f"Generation 1: {one['binary']}", flush=True)
    second, two = generation(inputs, first, folder / "two")
    return finish(folder, description, inputs, first, one, second, two)


def finish(folder, description, inputs, first, one, second, two):
    check(two["producer"] == one["binary"], "generation 2 used the wrong producer")
    print(f"Generation 2: {two['output']['executable']}", flush=True)
    third, three = generation(inputs, second, folder / "three")
    check(three["producer"] == two["output"]["executable"], "generation 3 used the wrong producer")
    same_build(two, three)
    check(compiler.file_digest(third) == compiler.file_digest(second), "executable changed on disk")
    print(f"Generation 3: {three['output']['executable']} ({len(three['output']['objects'])} matching objects)",
          flush=True)
    report = {**description, "generations": {
        name: {"report": compiler.file_digest(folder / name / "generation.json"),
               "executable": compiler.file_digest(exe)}
        for name, exe in (("one", first), ("two", second), ("three", third))
    }, "objects": len(two["output"]["objects"]), "core": two["snapshot"]["sha256"]}
    write(folder / "rebuild.json", report)
    return report


def verify_generation(inputs, folder, producer, saved, *, sandbox="/usr/bin/bwrap"):
    """Read the trace, objects, cache and IR again without running the archived tools."""
    tools, identity = tool_identity(regular(producer), regular(inputs.adapter), inputs.sdk)
    check(saved["identity"] == identity and saved["producer"] == tools["compiler"]
          and saved["adapter"] == tools["adapter"] and saved["sdk"] == tools["sdk"]
          and saved["mode"] == "default" and saved["sources"] == inputs.files
          and saved["linker"] == inputs.linker.hashes, "generation inputs or producer changed")
    allowed = {sandbox, "/host/compiler", "/host/adapter", *inputs.linker.executables}
    snapshot_command = ["program", "snapshot", "default", "/sdk", *source_args(inputs.files)]
    for step, field, args in (("build", "trace", inputs.command(identity)), ("core", "snapshotTrace", snapshot_command)):
        log = folder / step / "trace"
        tools = isolation.processes(log, allowed)
        check(tools == saved[field]["tools"] and saved[field]["args"] == args
              and isolation.requests(log, "/host/compiler") == [args]
              and not regular(folder / step / "stderr").read_bytes(), f"changed execution trace for {step}")
        if step == "core":
            check(tools == sorted([sandbox, "/host/compiler"]), "unexpected tools producing compiler IR")
    row = json.loads(regular(folder / "build/stdout.json").read_bytes())
    exe, observed = artifacts(folder / "build", row, saved["trace"], identity, inputs.linker,
                              inputs.metadata, sandbox=sandbox)
    check(observed == saved["output"], "modified rebuild artifacts")
    with gzip.open(regular(folder / "core/stdout.jsonl.gz"), "rb") as stream:
        check(inspect_snapshot(stream, observed["objects"]) == saved["snapshot"],
              "modified compiler IR or ownership projection")
    return exe


def archived(out, report, generations, profile):
    """Verify the closed set of archived inputs independently of the reader's installed SDK."""
    folder = out / "rebuilds" / report["directory"]
    check(folder.parent == out / "rebuilds" and folder.resolve(strict=True) == folder, "invalid archive root")
    check(all(len(report[key]) == 64 and set(report[key]) <= set("0123456789abcdef")
              for key in ("sdk", "adapter", "core")), "invalid compiler digest")
    check(report["seed"] == json.loads(regular(out / "seed" / profile / "manifest.json").read_bytes())
          and report["environment"] == isolation.ENVIRONMENT, "different seed or execution environment")
    sdk = out / "sdk" / report["sdk"]
    check(sdk.resolve(strict=True) == sdk and compiler.file_digest(regular(sdk / "manifest.json")) == sdk.name,
          "changed SDK manifest")
    metadata = json.loads((sdk / "manifest.json").read_bytes())
    check(metadata["compiler"]["profile"] == profile and metadata["nativeFlags"] == report["nativeFlags"],
          "changed SDK settings")
    one = generations["one"]
    producer = regular(folder / "one/compiler-1")
    check(one["producer"] == report["seed"] and compiler.file_digest(producer) == one["binary"]
          == report["generations"]["one"]["executable"] and inventory(folder / "one/compiler") == one["inputs"],
          "changed compiler built by the seed")
    check(inventory(folder / "one/compiler/src") == report["sources"] and
          compiler.file_digest(regular(folder / "adapter")) == report["adapter"], "changed compiler inputs")
    native = report["hostInputs"]
    [collect] = [path for path in native if path.endswith("/collect2")]
    links = generations["two"]["output"]["linkedInputs"]
    startup = tuple(name for name, _ in links if not name.startswith(("/out/", "/sdk/")))
    # The archive records the original host dependencies by content. The
    # reader does not need the original system files or a native toolchain.
    linker = isolation.Linker({}, ("/usr/bin/cc", collect, "/usr/bin/ld"), startup, native)
    inputs = Inputs(folder / "sources", report["sources"], sdk, metadata, folder / "adapter", linker)
    check(inventory(inputs.sources) == inputs.files and
          inventory(sdk) == {**metadata["files"], "manifest.json": sdk.name}, "changed source or SDK bytes")
    for key in ("two", "three"):
        saved = generations[key]
        producer = verify_generation(inputs, folder / key, producer, saved)
        check(compiler.file_digest(producer) == report["generations"][key]["executable"]
              and saved["snapshot"]["sha256"] == report["core"]
              and len(saved["output"]["objects"]) == report["objects"], f"generation {key} summary differs")


def restore(root, out, manifest, adapter, sdk, metadata, linker, report):
    """Revalidate a completed artifact before using its binaries for measurements."""
    folder = out / "rebuilds" / report["directory"]
    check(folder.parent == out / "rebuilds" and folder.resolve(strict=True) == folder,
          "invalid retained build directory")
    check(json.loads(regular(folder / "rebuild.json").read_bytes()) == report,
          "retained rebuild report changed")
    check(report["schemaVersion"] == 1 and report["seed"] == manifest
          and report["environment"] == isolation.ENVIRONMENT
          and report["supervision"] == isolation.fingerprint({
              name: isolation.command(name) for name in ("bwrap", "strace", "ldd")})
          and report["adapter"] == compiler.file_digest(adapter)
          and report["adapter"] == compiler.file_digest(regular(folder / "adapter"))
          and report["sdk"] == sdk.name and report["linker"] == linker,
          "rebuild and verification inputs differ")
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        check(copy_sources(root, Path(tmp)) == report["sources"], "compiler sources changed")
    binaries = {"one": folder / "one/compiler-1",
                **{key: folder / key / "build/out/work/0/program" for key in ("two", "three")}}
    data = {}
    for key, executable in binaries.items():
        record = report["generations"][key]
        path = regular(folder / key / "generation.json")
        check(compiler.file_digest(regular(executable)) == record["executable"] and
              compiler.file_digest(path) == record["report"], f"generation changed: {key}")
        data[key] = json.loads(path.read_bytes())
    native = isolation.Linker.inspect(root, linker["path"], binaries["one"], adapter, sdk,
                                      metadata["nativeFlags"])
    check(native.hashes == report["hostInputs"], "native link environment changed")
    inputs = Inputs(folder / "sources", report["sources"], sdk, metadata, folder / "adapter", native)
    inputs.verify()
    same_build(data["two"], data["three"])
    for key, previous in (("two", "one"), ("three", "two")):
        executable = verify_generation(inputs, folder / key, binaries[previous], data[key],
                                       sandbox=str(isolation.command("bwrap")))
        check(executable == binaries[key] and data[key]["snapshot"]["sha256"] == report["core"],
              f"generation {key} summary differs")
    return inputs, binaries, data["two"]
