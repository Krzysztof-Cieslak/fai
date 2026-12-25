#!/usr/bin/env python3
"""Exercise a relocated language server on its public, byte-framed stdio interface."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlsplit
from urllib.request import url2pathname

from client_packages import Project, package, write


def frame(message):
    body = json.dumps({"jsonrpc": "2.0", **message}, ensure_ascii=False).encode()
    return f"Content-Length: {len(body)}\r\n\r\n".encode() + body


def read_frames(output, events):
    try:
        while header := output.readline():
            assert header.startswith(b"Content-Length: "), header
            length = int(header.partition(b":")[2])
            assert 0 < length <= 134217728
            assert output.readline() == b"\r\n"
            message = json.loads(output.read(length))
            assert message["jsonrpc"] == "2.0", message
            events.put(message)
    except Exception as error:
        events.put(error)
    finally:
        events.put(EOFError("language server stopped"))


class Editor:
    def __init__(self, client, root, encoding="utf-16", options=None):
        self.root = root
        self.events = queue.Queue()
        self.history = []
        self.sequence = 0
        self.server = subprocess.Popen([client, "-C", root, "lsp"], cwd=root,
                                       env=Project(client, root).env, stdin=subprocess.PIPE,
                                       stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.reader = threading.Thread(target=read_frames, args=(self.server.stdout, self.events), daemon=True)
        self.reader.start()
        try:
            capabilities = {"workspace": {"didChangeWatchedFiles": {"dynamicRegistration": True}}}
            if encoding == "utf-8":
                capabilities["general"] = {"positionEncodings": ["utf-8", "utf-16"]}
            settings = {"capabilities": capabilities, "initializationOptions": options or {}}
            result = self.request("initialize", settings)
            self.capabilities = result["capabilities"]
            assert self.capabilities["positionEncoding"] == encoding, result
            self.notify("initialized", {})
            registration = self.wait(lambda event: event.get("method") == "client/registerCapability")
            assert registration["id"] == "fai/watch-files"
            watcher, = registration["params"]["registrations"]
            assert watcher["method"] == "workspace/didChangeWatchedFiles"
            assert watcher["registerOptions"]["watchers"] == [
                {"globPattern": "**/" + name, "kind": 7}
                for name in ["*.fai", "fai.toml", "fai.local.toml", "fai.lock", "fai.local.lock"]]
            self.send({"id": registration["id"], "result": None})
        except BaseException:
            self.close(False)
            raise

    def __enter__(self):
        return self

    def __exit__(self, kind, *_):
        self.close(kind is None)

    def close(self, clean):
        try:
            if clean:
                assert self.request("shutdown", None) is None
                self.notify("exit", None)
                assert self.server.wait(timeout=30) == 0, self.server.stderr.read()
        finally:
            if self.server.poll() is None:
                self.server.kill()
            self.server.wait(timeout=20)
            self.reader.join(timeout=5)
            self.server.stdin.close()
            self.server.stdout.close()
            self.server.stderr.close()

    def send(self, data):
        self.server.stdin.write(frame(data))
        self.server.stdin.flush()

    def wait(self, matches):
        deadline = time.monotonic() + 60
        while True:
            try:
                event = self.events.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty as error:
                raise AssertionError(("missing language server reply", self.history[-4:])) from error
            if isinstance(event, Exception):
                if self.server.poll() is not None:
                    raise AssertionError(self.server.stderr.read()) from event
                raise event
            self.history.append(event)
            if matches(event):
                return event
            assert "id" not in event, event

    def request(self, method, params, error=None):
        self.sequence += 1
        identifier = self.sequence if self.sequence % 2 else f"r-{self.sequence}-λ"
        self.send({"method": method, "id": identifier, "params": params})
        result = self.wait(lambda msg: msg.get("id") == identifier)
        if error is not None:
            assert result["error"]["code"] == error and "result" not in result, result
            return result["error"]["message"]
        assert "error" not in result, result
        return result["result"]

    def notify(self, method, params):
        self.send({"method": method, "params": params})

    def uri(self, name):
        return (self.root / name).as_uri()

    def open(self, name, text):
        uri = self.uri(name)
        self.notify("textDocument/didOpen", {"textDocument": {
            "uri": uri, "text": text, "version": 1, "languageId": "fai"}})
        return uri

    def change(self, uri, *changes):
        self.notify("textDocument/didChange", {"textDocument": {"uri": uri, "version": self.sequence + 2},
                                               "contentChanges": list(changes)})

    def watched(self, name, change=2):
        self.notify("workspace/didChangeWatchedFiles", {"changes": [{"uri": self.uri(name), "type": change}]})

    def project(self, state="ready"):
        def match(event):
            if event.get("method") != "$/fai/projectStatus":
                return False
            assert state == "failed" or event["params"]["state"] != "failed", self.history[-5:]
            return event["params"]["state"] == state
        return self.wait(match)["params"]["generation"]

    def diagnostics(self, uri):
        msg = self.wait(lambda event: event.get("method") == "textDocument/publishDiagnostics"
                        and event["params"]["uri"] == uri)
        return msg["params"]["diagnostics"]

    def codes(self, uri):
        return [item["code"] for item in self.diagnostics(uri)]

    def at(self, method, uri, line, column, **extra):
        params = {"textDocument": {"uri": uri}, "position": {"line": line, "character": column}}
        return self.request("textDocument/" + method, {**params, **extra})

    def hover(self, uri, line, column):
        return self.at("hover", uri, line, column)["contents"]["value"]


@contextmanager
def hold(path):
    path.parent.mkdir(exist_ok=True)
    with path.open("a+b") as file:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(file, fcntl.LOCK_EX)
        yield


def restoration(client, root):
    dependency = package("lib")
    manifest = package("app", extra="[dependencies]\nlib = {path = 'lib'}\n")
    main = "module App\nimport lib.Values\nlet answer = Values.value\n"
    values = "module Values\npublic value : Int\nlet value = 42\n"
    write(root / "fai.toml", manifest)
    write(root / "src/App.fai", main)
    write(root / "lib/fai.toml", dependency)
    write(root / "lib/src/Values.fai", values)
    lock = root / ".fai/metadata.lock"
    with Editor(client, root) as editor:
        generation = editor.project()
        uri = editor.open("src/App.fai", main)
        assert editor.diagnostics(uri) == []
        assert editor.at("definition", uri, 2, 22)[0]["uri"] == editor.uri("lib/src/Values.fai")
        before = (root / "fai.lock").read_bytes()
        manifest_uri = editor.open("fai.toml", "manifest-version = [broken")
        assert "FAI0800" in editor.codes(manifest_uri)
        editor.change(manifest_uri, {"text": "manifest-version=1\n# λ\n  🌍=1\n"})
        problem, = editor.diagnostics(manifest_uri)
        assert problem["code"] == "FAI0800" and problem["range"] == {
            "start": {"line": 2, "character": 2}, "end": {"line": 2, "character": 4}
        }, problem
        assert (root / "fai.lock").read_bytes() == before
        with hold(lock):
            write(root / "fai.toml", manifest.replace("lib =", "other ="))
            editor.watched("fai.toml")
            assert editor.project("restoring") > generation
            assert editor.request("workspace/symbol", {"query": "answer"})
            write(root / "fai.toml", manifest + "extra = {path = 'lib'}\n")
            editor.watched("fai.toml")
            assert "Int" in editor.hover(uri, 2, 5)
            assert (root / "fai.lock").read_bytes() == before
        assert editor.project() >= generation + 2
        assert editor.diagnostics(uri) == []
        assert "Int" in editor.hover(uri, 2, 5)
        dep = editor.open("lib/src/Values.fai", values)
        assert "Int" in editor.hover(dep, 2, 5)
        editor.change(dep, {"text": values.replace("42", "true")})
        assert "FAI3004" in editor.codes(dep)
        editor.change(dep, {"text": values.replace("Int", "Bool").replace("42", "true")})
        assert "Bool" in editor.hover(uri, 2, 5)
        write(root / "fai.toml", manifest.replace("lib =", "other ="))
        editor.watched("fai.toml")
        editor.project()
        assert "FAI2021" in editor.codes(uri)


def pending(client, root):
    write(root / "fai.toml", package("app"))
    with hold(root / ".fai/metadata.lock"):
        with Editor(client, root) as editor:
            editor.project("restoring")
            assert isinstance(editor.request("workspace/symbol", {"query": ""}), list)
    assert not (root / "fai.lock").exists()


def workspace(client, root):
    dep = "module Dep\npublic value : Int\nlet value = 42\n"
    main = "module Main\nlet copied = Dep.value\nlet sorted = List.sort [3, 2]\n"
    write(root / "Dep.fai", dep)
    write(root / "Main λ.fai", main)
    with Editor(client, root) as editor:
        uri = editor.open("Main λ.fai", main)
        assert editor.diagnostics(uri) == []
        assert "Int" in editor.hover(uri, 1, 6)
        definition, = editor.at("definition", uri, 1, 19)
        assert definition["uri"] == editor.uri("Dep.fai")
        std, = editor.at("definition", uri, 2, 19)
        source = Path(url2pathname(urlsplit(std["uri"]).path))
        assert source.name == "List.fai" and not source.stat().st_mode & 0o222
        assert "module List" in source.read_text(encoding="utf-8")
        editor.notify("textDocument/didOpen", {"textDocument": {
            "uri": std["uri"], "text": "broken", "languageId": "fai", "version": 1}})
        assert editor.diagnostics(std["uri"]) == []
        assert editor.at("definition", uri, 2, 19) == [std]
        write(root / "Dep.fai", dep.replace("Int", "Bool").replace("42", "false"))
        editor.watched("Dep.fai")
        assert "Bool" in editor.hover(uri, 1, 6)
        (root / "Dep.fai").unlink()
        editor.watched("Dep.fai", 3)
        assert "FAI2008" in editor.codes(uri)
        write(root / "Dep.fai", dep)
        editor.watched("Dep.fai", 1)
        assert editor.diagnostics(uri) == []
        unsaved = editor.open("Dep.fai", dep.replace("Int", "Bool").replace("42", "true"))
        editor.watched("Dep.fai")
        assert "Bool" in editor.hover(uri, 1, 6)
        editor.notify("textDocument/didClose", {"textDocument": {"uri": unsaved}})
        assert "Int" in editor.hover(uri, 1, 6)


def protocol(client, root):
    with Editor(client, root, "utf-8") as editor:
        for method in ("hover", "definition", "references", "prepareRename", "rename", "completion",
                       "signatureHelp", "formatting", "rangeFormatting", "onTypeFormatting",
                       "documentSymbol", "codeAction", "inlayHint", "semanticTokens/full"):
            editor.request("textDocument/" + method, {}, -32602)
        editor.request("workspace/symbol", {}, -32602)
        editor.request("unknown/operation", {}, -32601)
        editor.request("shutdown", {"unexpected": True}, -32602)
        uri = editor.open("Main.fai", 'module Main\nlet x = "🌍" ++ missing\n')
        issue, = editor.diagnostics(uri)
        start = len('let x = "🌍" ++ '.encode())
        assert issue["code"] == "FAI2001" and issue["range"]["start"] == {"line": 1, "character": start}, issue
        editor.change(uri, {"range": {"start": {"line": 1, "character": start},
                                      "end": {"line": 1, "character": start + 7}}, "text": '"λ"'})
        assert editor.diagnostics(uri) == []
        assert "String" in editor.hover(uri, 1, 4)


def immediate_exit(client, root):
    write(root / "fai.toml", package("shutdown"))
    write(root / "src/Main.fai", "module Main\nexample: true\n")
    project = Project(client, root)
    project.run(root, "resolve", "--offline")
    lock = (root / "fai.lock").read_bytes()
    messages = [
        {"id": 1, "method": "initialize", "params": {"rootUri": root.as_uri(), "capabilities": {}}},
        {"method": "initialized", "params": {}},
        {"id": 2, "method": "shutdown", "params": None},
        {"method": "exit", "params": None},
    ]
    result = subprocess.run([client, "lsp", "-C", root], cwd=root, env=project.env,
                            input=b"".join(map(frame, messages)), capture_output=True, timeout=45)
    assert result.returncode == 0 and b'"capabilities"' in result.stdout and b'"id":2' in result.stdout, result
    assert (root / "fai.lock").read_bytes() == lock


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, required=True)
    parser.add_argument("--only")
    args = parser.parse_args()
    for case in [workspace, protocol, restoration, pending, immediate_exit]:
        if not args.only or case.__name__ == args.only:
            with tempfile.TemporaryDirectory(prefix="fai-editor-") as directory:
                case(args.fai.resolve(), Path(directory).resolve())
                print("Language server:", case.__name__, "passed", flush=True)


if __name__ == "__main__":
    main()
