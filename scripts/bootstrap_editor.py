"""Bounded stdio LSP replay for an unsaved, multi-file Fai workspace."""

import json
from pathlib import Path
import queue
import subprocess
import threading
import time

from bootstrap_native import check


def read(stream):
    size = None
    while True:
        line = stream.readline(8192)
        if not line:
            raise EOFError("language server closed the response stream")
        if line in (b"\n", b"\r\n"):
            break
        if line.lower().startswith(b"content-length:"):
            check(size is None, "duplicate LSP content length")
            size = int(line.partition(b":")[2])
    check(size is not None and 0 < size <= 16 << 20, "invalid LSP response size")
    body = stream.read(size)
    check(len(body) == size, "truncated LSP response")
    message = json.loads(body)
    check(message.get("jsonrpc") == "2.0", "invalid LSP envelope")
    return message


class Editor:
    def __init__(self, tool, root, env):
        self.messages = queue.Queue()
        self.notifications = []
        self.sequence = 0
        self.server = subprocess.Popen([tool, "--no-local", "--offline", "-C", root, "lsp"],
                                       cwd=root, env=env, stdin=subprocess.PIPE,
                                       stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.reader = threading.Thread(target=self.receive, daemon=True)
        self.reader.start()

    def receive(self):
        try:
            while True:
                self.messages.put(read(self.server.stdout))
        except (OSError, EOFError, ValueError) as error:
            self.messages.put(error)

    def send(self, **fields):
        raw = json.dumps({"jsonrpc": "2.0", **fields}, ensure_ascii=False).encode()
        self.server.stdin.write(f"Content-Length: {len(raw)}\r\n\r\n".encode() + raw)
        self.server.stdin.flush()

    def response(self, match, timeout=180):
        deadline = time.monotonic() + timeout
        while True:
            try:
                value = self.messages.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty as error:
                raise ValueError("language server response deadline expired") from error
            if isinstance(value, Exception):
                raise ValueError(f"language server transport error: {value}")
            if "method" in value and "id" in value:
                self.send(id=value["id"], result=None)
            elif match(value):
                return value
            elif "method" in value:
                self.notifications.append(value)
            else:
                raise ValueError(f"unexpected LSP response: {value}")

    def call(self, method, params, error=False):
        self.sequence += 1
        self.send(id=self.sequence, method=method, params=params)
        row = self.response(lambda item: item.get("id") == self.sequence)
        check(("error" in row) == error, f"unexpected {method} response: {str(row)[:500]}")
        return row["error" if error else "result"]

    def notify(self, method, params):
        self.send(method=method, params=params)

    def diagnostics(self, uri):
        def matching(message):
            return (message.get("method") == "textDocument/publishDiagnostics"
                    and message["params"]["uri"] == uri)
        message = self.response(matching)
        return message["params"]["diagnostics"]

    def close(self, success):
        try:
            if success:
                self.call("shutdown", None)
                self.notify("exit", None)
                self.server.stdin.close()
                check(self.server.wait(timeout=30) == 0, "language server shutdown failed")
        finally:
            if self.server.poll() is None:
                self.server.kill()
            self.server.wait(timeout=30)
            self.reader.join(timeout=5)
            self.server.stdin.close()
            self.server.stdout.close()
            errors = self.server.stderr.read()
            self.server.stderr.close()
            if errors:
                print("LSP stderr:", errors[-1000:].decode(errors="replace"), flush=True)
                check(not success, "language server wrote unexpected diagnostics")


def position(source, needle, offset, encoding):
    index = source.index(needle) + offset
    prefix = source[:index]
    last = prefix.split("\n")[-1]
    count = len(last.encode()) if encoding == "utf-8" else len(last.encode("utf-16-le")) // 2
    return {"line": prefix.count("\n"), "character": count}


def edit(text, before, after, encoding):
    start = position(text, before, 0, encoding)
    end = position(text, before, len(before), encoding)
    return {"range": {"start": start, "end": end}, "text": after}


def scenario(tool, root, env, encoding):
    doc = Path(root, "Client.fai")
    other = Path(root, "Arithmetic.fai")
    disk = doc.read_bytes()
    text = disk.decode() + """
// Coordinates after 🙂 and λ use the negotiated encoding.
let sample = ("🙂λ", Arithmetic.inc 41)
let point = { x = 1, y = 2 }
let readX = point.x
let total = Arithmetic.Nested.sum 40 2
let   messy    = 4+5
"""
    document = {"uri": doc.as_uri()}
    all_lines = {"start": {"line": 0, "character": 0},
                 "end": {"line": text.count("\n"), "character": 0}}
    observations = {}
    editor = Editor(tool, root, env)
    success = False
    try:
        result = editor.call("initialize", {
            "processId": None, "rootUri": root.as_uri(),
            "capabilities": {"general": {"positionEncodings": [encoding]}},
        })
        check(result["capabilities"].get("positionEncoding", "utf-16") == encoding,
              f"server did not negotiate {encoding}")
        editor.notify("initialized", {})

        def opened(path, content):
            editor.notify("textDocument/didOpen", {"textDocument": {
                "uri": path.as_uri(), "version": 1, "languageId": "fai", "text": content,
            }})
            issues = editor.diagnostics(path.as_uri())
            check(issues == [], f"initial diagnostics: {issues[:2]}")

        opened(doc, text)

        def request(method, needle=None, offset=0, *, error=False, **fields):
            params = {"textDocument": document, **fields}
            if needle is not None:
                params["position"] = position(text, needle, offset, encoding)
            return editor.call("textDocument/" + method, params, error)

        use = "Arithmetic.inc 41"
        cursor = len("Arithmetic.i")
        observations["hover"] = request("hover", use, cursor)
        check("Increment λ." in str(observations["hover"]), "missing cross-file hover documentation")
        observations["definition"] = request("definition", use, cursor)
        check(observations["definition"][0]["uri"] == other.as_uri(), "wrong definition source")
        observations["local"] = request("definition", "inc n)", 4)
        observations["references"] = request("references", use, cursor, context={"includeDeclaration": True})
        observations["prepare"] = request("prepareRename", use, cursor)
        observations["rename"] = request("rename", use, cursor, newName="increment")
        check(len(observations["rename"]["changes"]) == 2, "rename omitted a module")
        observations["reordered"] = request("rename", use, cursor, newName="successor")
        check(len(observations["reordered"]["changes"]) == 2, "rename changed declaration order")
        observations["keyword"] = request("rename", use, cursor, newName="let", error=True)
        observations["conflict"] = request("rename", use, cursor, newName="log", error=True)
        check(observations["keyword"] != observations["conflict"], "invalid names and collisions conflated")
        observations["hoverAfterRename"] = request("hover", use, cursor)
        check(observations["hover"] == observations["hoverAfterRename"], "speculation mutated an overlay")
        observations["symbols"] = request("documentSymbol")
        observations["workspace"] = editor.call("workspace/symbol", {"query": "twic"})
        items = request("completion", use, len("Arithmetic."))
        inc = next((item for item in items if item["label"] == "inc"), None)
        check(inc is not None, "missing module completion")
        resolved = editor.call("completionItem/resolve", inc)
        check("documentation" in resolved, "missing completion documentation")
        # Completion identities are local to a server process. Exercise them
        # through resolve and compare the resulting public content.
        resolved.pop("data", None)
        observations["completion"] = resolved
        observations["fields"] = request("completion", "point.x", 6)
        check([item["label"] for item in observations["fields"]] == ["x", "y"], "wrong record fields")
        observations["signature"] = request("signatureHelp", "sum 40 2", 7)
        check(observations["signature"]["activeParameter"] == 1, "incorrect active parameter")
        observations["hints"] = request("inlayHint", range=all_lines)
        observations["tokens"] = request("semanticTokens/full")
        formatting = {"tabSize": 2, "insertSpaces": True}
        observations["format"] = request("formatting", options=formatting)
        observations["rangeFormat"] = request("rangeFormatting", options=formatting, range=all_lines)
        observations["onType"] = request("onTypeFormatting", "4+5\n", 4, ch="\n", options=formatting)
        check("let messy = 4 + 5" in observations["format"][0]["newText"], "overlay was not formatted")

        def change(version, before, after):
            nonlocal text
            editor.notify("textDocument/didChange", {
                "textDocument": {**document, "version": version},
                "contentChanges": [edit(text, before, after, encoding)],
            })
            text = text.replace(before, after, 1)
            return editor.diagnostics(document["uri"])

        issues = change(2, use, "inc 41")
        check(any(issue["code"] == "FAI2001" for issue in issues), f"missing name failure: {issues[:2]}")
        observations["nameLocation"] = [(item["code"], item["range"]) for item in issues]
        actions = request("codeAction", range=all_lines, context={"diagnostics": issues})
        check(any("Arithmetic.inc" in item["title"] for item in actions), "missing qualification edit")
        observations["actions"] = actions
        check(change(3, "inc 41", use) == [], "repair left stale diagnostics")
        observations["repaired"] = request("hover", use, cursor)
        check(observations["repaired"] == observations["hover"], "hover did not recover")
        missing = change(4, "let   messy", "public let messy")
        check(len(missing) == 1 and missing[0]["code"] == "FAI3003", "missing public signature accepted")
        observations["signatureAction"] = request("codeAction", range=all_lines,
                                                  context={"diagnostics": missing})
        check("public messy : Int" in str(observations["signatureAction"]), "missing inferred signature")
        check(change(5, "public let messy", "let   messy") == [], "failed to restore private value")
        check(change(6, "4+5", "4+5\nexample: messy = 0") == [], "an example ran before save")
        editor.notify("textDocument/didSave", {"textDocument": document})
        observations["save"] = editor.diagnostics(document["uri"])
        check([d["code"] for d in observations["save"]] == ["FAI6001"], "save missed a failing example")
        check(change(7, "4+5\nexample: messy = 0", "4+5") == [], "save diagnostic survived repair")
        nested = ('4+5\nmodule Inner =\n  foreign "clock_tick" tick : Unit -> Int / { Clock }\n'
                  '  let read u = tick u')
        check(change(8, "4+5", nested) == [], "a foreign declaration must type-check without linking")
        outline = request("documentSymbol")
        inner = [entry for entry in outline if entry["name"] == "Inner"]
        check(len(inner) == 1 and len(inner[0]["children"]) == 1
              and inner[0]["children"][0]["name"].split(".")[-1] == "read",
              "nested outline must include the binding and omit the foreign declaration")
        observations["nativeOutline"] = outline
        check(change(9, nested, "4+5") == [], "failed to remove the nested declaration")
        check(request("documentSymbol") == observations["symbols"], "restored outline differs")
        original = other.read_text(encoding="utf-8")
        opened(other, original.replace("Increment λ.", "Unsaved docs."))
        observations["crossFile"] = request("hover", use, cursor)
        check("Unsaved docs." in str(observations["crossFile"]), "provider edit was ignored")
        editor.notify("textDocument/didClose", {"textDocument": {"uri": other.as_uri()}})
        observations["closed"] = request("hover", use, cursor)
        check(observations["closed"] == observations["hover"], "closing a document left stale results")
        check(doc.read_bytes() == disk and other.read_text(encoding="utf-8") == original,
              "editor writes escaped their overlays")
        success = True
        return observations
    finally:
        editor.close(success)
