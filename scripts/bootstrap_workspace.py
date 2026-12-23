"""Verify native workspace replies across edits, reuse and process replacement."""

import hashlib
import json
from pathlib import Path
import queue
import subprocess
import threading
import time

from bootstrap_native import check
import bootstrap_rebuild as rebuild
import compiler


def identity(label):
    return hashlib.sha256(label.encode()).hexdigest()


MAIN = identity("Main.fai")
PROVIDER = identity("Provider.fai")
RESPONSE_LIMIT = 128 << 20
PROGRAM = """module Main
let projected = Provider.item
public main : Runtime -> Unit / { Console }
let main rt = rt.console.writeLine (Int.toString (Provider.add 40))
"""


def provider(offset=2, text=False, comment=""):
    value = 'public item : String\nlet item = "item"' if text else "public item : Int\nlet item = 1"
    return f"module Provider\n{comment}{value}\npublic add : Int -> Int\nlet add x = x + {offset}\n"


def document_stream(read, expected):
    """Require the exact source set before exposing a streamed editor revision."""
    updates = []
    remaining = set(expected)
    while True:
        frame = read()
        if "progress" not in frame:
            count = frame.get("documentCount")
            check(not remaining and "documents" not in frame and type(count) is int and count == len(updates),
                  "missing or inconsistent document footer")
            return {**frame, "documents": updates}
        row = frame["progress"]
        check(set(frame) == {"schemaVersion", "progress"} and isinstance(row, list) and len(row) == 3
              and isinstance(row[0], str) and row[0] in remaining, "unexpected document update")
        remaining.remove(row[0])
        updates.append(row)


class Workspace:
    def __init__(self, cli, directory, cache, linker, kit):
        package = cli.parent.parent
        self.work = directory / "work"
        self.contents = {}
        self.documents = {}
        self.directory = directory
        self.replies = queue.Queue()
        directory.mkdir()
        sdk = package / "sdk"
        metadata = json.loads((sdk / "manifest.json").read_bytes())
        suffix = cli.suffix
        tools = package / "libexec"
        args = [tools / ("fai-compiler" + suffix), "program", "--target", kit["target"], "workspace",
                "default", tools / ("fai-clif-adapter" + suffix), kit["toolBuildId"], cache,
                self.work, linker, sdk, *metadata["nativeFlags"]]
        self.process = subprocess.Popen(args, cwd=directory, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.reader = threading.Thread(target=self.receive, daemon=True)
        self.reader.start()

    def __enter__(self):
        try:
            ready = self.exchange("cancel")
            check(ready["ok"] and not ready["cancelled"], "invalid initial workspace state")
            return self
        except BaseException:
            self.__exit__(True, None, None)
            raise

    def __exit__(self, kind, value, trace):
        if kind is not None:
            self.process.kill()
        try:
            self.process.stdin.close()
            status = self.process.wait(timeout=90)
        finally:
            if self.process.poll() is None:
                self.process.kill()
                self.process.wait(timeout=30)
            self.reader.join(timeout=5)
            self.process.stdout.close()
        if kind is None:
            check(status == 0, f"candidate workspace exited with {status}")

    def receive(self):
        try:
            while line := self.process.stdout.readline(RESPONSE_LIMIT + 1):
                self.replies.put(line)
                if len(line) > RESPONSE_LIMIT:
                    break
        finally:
            self.replies.put(None)

    def frame(self, deadline):
        remaining = deadline - time.monotonic()
        check(remaining > 0, "workspace reply deadline expired")
        try:
            raw = self.replies.get(timeout=remaining)
        except queue.Empty as error:
            raise ValueError("workspace reply deadline expired") from error
        check(raw and len(raw) <= RESPONSE_LIMIT and raw.endswith(b"\n"), "incomplete or oversized workspace reply")
        result = json.loads(raw)
        check(result.get("schemaVersion") == 1 and "error" not in result,
              f"invalid workspace response: {str(result)[:400]}")
        return result

    def exchange(self, command, *, stream=None):
        self.process.stdin.write((command + "\n").encode())
        self.process.stdin.flush()
        deadline = time.monotonic() + 300
        if stream is None:
            return self.frame(deadline)
        return document_stream(lambda: self.frame(deadline), stream)

    def request(self, name, action, source, ok=True, *, streamed=False):
        files = {MAIN: PROGRAM, PROVIDER: source}
        entry = MAIN if action == "build" else ""
        frame = ["fai-workspace-1", action, entry]
        for key, text in files.items():
            change = self.contents.get(key) != text
            if change:
                (self.work / f"{key}.fai").write_bytes(text.encode())
            frame += ["source", key, "read" if change else "keep", "", "", "selected"]
        if action == "describe":
            if streamed:
                frame.append("events")
            for digest, _ in self.documents.values():
                frame += ["known", digest]
        (self.work / "request").write_bytes("\0".join([*frame, "end"]).encode())
        result = self.exchange("request", stream={*files, *standard_keys()} if streamed else None)
        rebuild.write(self.directory / (name + ".json"), result)
        check(result["ok"] is ok and bool(result["diagnostics"]) != ok,
              f"{name}: unexpected diagnostics {result['diagnostics'][:3]}")
        self.contents = files
        return result

    def describe(self, name, source, changed, *, streamed=False):
        result = self.request(name, "describe", source, streamed=streamed)
        documents = {}
        updates = set()
        for path, digest, body in result["documents"]:
            check(path not in documents and len(digest) == 64, f"{name}: invalid document key")
            if body is None:
                check(path in self.documents and self.documents[path][0] == digest,
                      f"{name}: invalid retained document")
                body = self.documents[path][1]
            else:
                updates.add(path)
            check(body["path"] == path, f"{name}: invalid document path")
            documents[path] = (digest, body)
        check(set(documents) == {MAIN, PROVIDER, *standard_keys()}, f"{name}: incomplete index")
        expected = set(documents) if changed is None else changed
        check(updates == expected, f"{name}: changed document set differs: {updates ^ expected}")
        self.documents = documents
        projected = [item for item in documents[MAIN][1]["definitions"] if item["key"] == "Main.projected"]
        check(len(projected) == 1, "missing inferred type for untouched consumer")
        return {"recomputed": result["executions"], "transferred": len(updates),
                "type": projected[0]["type"], "index": rebuild.digest(documents)}

    def build(self, name, source, expected):
        result = self.request(name, "build", source)
        binary = rebuild.regular(Path(result["program"]))
        answer = subprocess.run([binary], capture_output=True, check=True, timeout=60)
        check(answer.stdout == expected and not answer.stderr, f"{name}: wrong native answer")
        objects = {item["name"]: compiler.file_digest(rebuild.regular(Path(item["file"])))
                   for item in result["objects"]}
        check(len(objects) == len(result["objects"]) and {"$launcher", "Provider.add"} <= objects.keys(),
              f"{name}: unexpected linked set")
        return {"objects": objects, "executable": compiler.file_digest(binary),
                "recomputed": result["executions"],
                "emitted": [item["name"] for item in result["objects"] if not item["hit"]],
                "memory": sum(item["memory"] for item in result["objects"])}


def standard_keys():
    return {"\0standard:" + path.stem for path in (compiler.ROOT / "std").rglob("*.fai")}


def qualify(cli, root, linker, kit):
    root.mkdir()
    observations = {}
    before = provider()
    after = provider(3)
    with Workspace(cli, root / "session", root / "cache", linker, kit) as active:
        first = active.request("first", "check", before)
        warm = active.request("warm", "check", before)
        check(first["revision"] == warm["revision"] and warm["executions"] == 0,
              "an unchanged check re-executed queries")
        observations["check"] = {"cold": first["executions"], "warm": warm["executions"]}
        initial = active.describe("initial", before, None, streamed=True)
        retained = active.describe("retained", before, set(), streamed=True)
        check(initial["index"] == retained["index"] and retained["recomputed"] == 0,
              "an unchanged document request recomputed its index")
        observations["initial"] = initial
        observations["retained"] = retained
        observations["moved"] = active.describe("moved", provider(comment="// λ\n"), {PROVIDER})
        change = active.describe("type", provider(text=True), {MAIN, PROVIDER}, streamed=True)
        check(initial["type"] == "Int" and change["type"] == "String", "stale consumer signature")
        observations["type"] = change
        invalid = active.request("invalid", "check", "module Provider\nlet value = missing\n", False)
        check(any(item["path"] == PROVIDER and item["code"] == "FAI2001"
                  for item in invalid["diagnostics"]), "missing failure on provider edit")
        repaired = active.describe("repair", before, {MAIN, PROVIDER})
        check(repaired["index"] == initial["index"], "repair changed the public index")
        cold = active.build("build", before, b"42\n")
        hot = active.build("repeated", before, b"42\n")
        check(len(cold["emitted"]) == len(cold["objects"]) and hot["memory"] == len(cold["objects"])
              and cold["objects"] == hot["objects"] and not hot["emitted"] and hot["recomputed"] == 0,
              "an unchanged build regenerated native code")
        edited = active.build("edit", after, b"43\n")
        check(edited["emitted"] == ["Provider.add"], "body-only change invalidated unrelated objects")
    with Workspace(cli, root / "fresh", root / "empty", linker, kit) as fresh:
        same = fresh.describe("type", provider(text=True), None)
        check(same["index"] == change["index"], "warm editor view differs from fresh evaluation")
        clean = fresh.build("build", after, b"43\n")
        check(edited["objects"] == clean["objects"] and edited["executable"] == clean["executable"],
              "warm native build differs from fresh evaluation")
    with Workspace(cli, root / "restart", root / "cache", linker, kit) as restarted:
        hits = restarted.build("cached", after, b"43\n")
        check(hits["objects"] == clean["objects"] and not hits["memory"] and not hits["emitted"],
              "replacement compiler failed to reuse the disk cache")
    observations["objects"] = len(cold["objects"])
    observations["changed"] = edited["emitted"]
    observations["warm"] = hot["memory"]
    observations["disk"] = len(hits["objects"])
    observations["executable"] = edited["executable"]
    rebuild.write(root / "observations.json", observations)
    return observations
