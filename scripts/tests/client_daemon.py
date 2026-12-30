#!/usr/bin/env python3
"""Drive the installed client and its isolated workspace daemon over real OS pipes."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import queue
import re
import socket
import subprocess
import tempfile
import threading
import time
import xml.etree.ElementTree as ET

from client_packages import Project, write


ECHO = """module Main
echo : Console -> Unit / { Console }
let echo c =
  match c.readLine () with
  | Err e -> c.writeError e
  | Ok None -> ()
  | Ok (Some line) ->
    let ignored = c.writeLine line
    echo c
public main : Runtime -> Unit / { Console }
let main r = echo r.console
"""
HELLO = """module Main
public main : Runtime -> Unit / { Console }
let main r = r.console.writeLine "hello"
"""


def lines(pipe):
    ready = queue.Queue()

    def transfer():
        for line in pipe:
            ready.put(line.rstrip(b"\r\n"))
        ready.put(None)

    threading.Thread(target=transfer, daemon=True).start()
    return lambda: ready.get(timeout=45)


class Daemon(Project):
    def __init__(self, client, root, endpoint):
        super().__init__(client, root)
        self.workspace = root / "workspace"
        self.workspace.mkdir()
        self.source = self.workspace / "Main.fai"
        self.env.update(FAI_RUNTIME_DIR=str(endpoint), FAI_DAEMON_IDLE_TIMEOUT="90",
                        FAI_RUN_TIMEOUT_MS="30000", RAYON_NUM_THREADS="2")

    def command(self, *args):
        return [self.client, "-C", self.workspace, "--color=never", *args]

    def invoke(self, *args, code=0, data=b"", **settings):
        process = subprocess.run(self.command(*args), cwd=self.workspace, env={**self.env, **settings},
                                 input=data, capture_output=True, timeout=120)
        assert process.returncode == code, (args, process.returncode, process.stdout[:1200], process.stderr[:1200])
        assert b"running in-process" not in process.stderr or "FAI_RUNTIME_DIR" in settings
        return process

    @contextmanager
    def spawn(self, *args):
        child = subprocess.Popen(self.command(*args), cwd=self.workspace, env=self.env, stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            yield child
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=20)
            child.stdin.close()
            child.stdout.close()
            child.stderr.close()

    def status(self):
        return self.invoke("daemon", "status").stdout.decode()

    def pid(self):
        status = self.status()
        match = re.search(r"pid (\d+), version .*, protocol 7,", status)
        assert match and "compiler build:" in status, status
        return int(match[1])

    def stop(self):
        return self.invoke("daemon", "stop").stdout

    def cleanup(self):
        self.stop()
        if os.name == "nt":
            # The daemon process itself can still be exiting after closing
            # the listener. Windows holds its inherited current directory
            # until exit, even once all idle compilers have been reaped.
            deadline = time.monotonic() + 15
            while True:
                try:
                    self.workspace.rename(self.root / "stopped")
                    break
                except PermissionError as error:
                    if error.winerror not in (5, 32) or time.monotonic() >= deadline:
                        raise
                    time.sleep(0.05)

    def compare(self, *args, code=0):
        direct = self.invoke("--no-daemon", "--message-format=json", *args, code=code)
        warm = self.invoke("--message-format=json", *args, code=code)
        assert (direct.stdout, direct.stderr) == (warm.stdout, warm.stderr), (direct, warm)
        return json.loads(warm.stdout)

    def revisions(self):
        assert "no daemon running" in self.status()
        write(self.source, "module Main\nlet answer = Lib.value\n")
        first = self.compare("check", "--no-examples", code=1)
        assert first["diagnostics"][0]["code"] == "FAI2008"
        pid = self.pid()
        dependency = self.workspace / "Lib.fai"
        write(dependency, "module Lib\npublic value : Int\nlet value = 7\n")
        assert self.compare("check")["ok"]
        self.compare("query", "type", "Main.answer")
        self.compare("query", "symbols")
        write(dependency, "module Lib\npublic value : Int\nlet value = true\n")
        mismatch = self.compare("check", "--no-examples", code=1)
        assert mismatch["diagnostics"][0]["primary"]["file"] == "Lib.fai"
        dependency.unlink()
        assert self.compare("check", "--no-examples", code=1) == first
        write(self.source, "module Main\nlet x = " + "(" * 150 + "1" + ")" * 150 + "\n")
        before = self.source.read_bytes()
        assert self.compare("check", code=1)["diagnostics"][0]["code"] == "FAI1023"
        self.invoke("fmt", code=1)
        assert self.source.read_bytes() == before
        write(self.source, "module Main\nlet x=1\n")
        self.compare("fmt", "--check", code=1)
        result = self.invoke("--message-format=json", "fmt")
        assert json.loads(result.stdout)["changed"] == ["Main.fai"]
        assert self.source.read_bytes() == b"module Main\n\nlet x = 1\n"
        assert self.pid() == pid
        assert re.search(r"commands served: [1-9]\d*", self.status())
        for _ in range(3):
            assert b"restarted" in self.invoke("daemon", "restart").stdout
            previous, pid = pid, self.pid()
            assert pid != previous
        assert b"stopped" in self.stop()
        assert b"no daemon running" in self.stop()

    def memory_query(self):
        source = """module Main

let transform f xs = List.map f xs
let reverse xs = List.reverse xs
let shared xs = (List.reverse xs, xs)
let suffix xs =
  let saved = List.tail xs
  (List.reverse xs, saved)
let nested xs = List.map (fun x -> [x]) xs
let flip xs = List.map (fun x -> if x then false else true) xs
let twice xs = List.reverse (List.reverse xs)
let mapped xs = List.reverse (List.map (fun x -> if x then false else true) xs)
let fold xs = List.foldr (fun x acc -> if x then acc else true) false xs
let answer = 1 / 0
let alias bytes = (Bytes.slice 0 128 bytes, Bytes.toString bytes)
let clean cc f = Wire.cleanup cc f
let allocating cc x = Wire.cleanup cc (fun _ -> [x])
type Expr = Number Int | Minus Expr Expr
let value tree = match tree with | Number x -> x | Minus a b -> value a - value b
let leaves tree = match tree with | Number _ -> 1 | Minus a b -> leaves a + leaves b
let search p t = match t with | Number n -> p n | Minus a b -> search p a || search p b
let reduce op t = match t with | Number x -> x | Minus a b -> op (reduce op a) (reduce op b)
type Rose = | Node (List Rose)
let size r = match r with | Node kids -> 1 + forest kids
let forest xs = match xs with | [] -> 0 | t :: rest -> size t + forest rest
"""
        write(self.source, source)
        info = json.loads(self.invoke("build-info").stdout)
        reverse = self.compare("query", "memory", "Main.reverse", "--explain")
        assert reverse["schemaVersion"] == 1 and reverse["target"]["path"] == "Main.reverse"
        assert reverse["compiler"] == {key: info[key] for key in ("version", "target", "toolBuildId")}
        assert reverse["total"]["allocation"]["kind"] == "mayRepeat", reverse
        assert reverse["assuming"]["total"]["allocation"] == {"kind": "zero", "maxObjects": 0}
        assert reverse["conditions"][0]["parameter"] == {"index": 1, "name": "xs"}
        assert reverse["total"]["stack"] == "constant"
        assert self.compare("query", "memory", "Main.fai:4:5", "--explain") == reverse
        shared = self.compare("query", "memory", "Main.shared")
        assert any(row["kind"] == "retainedInput" and row["parameter"]["name"] == "xs"
                   for row in shared["findings"]), shared
        suffix = self.compare("query", "memory", "Main.suffix")
        assert suffix["assuming"] is None and suffix["total"]["allocation"]["kind"] == "mayRepeat"
        callback = self.compare("query", "memory", "Main.transform")
        assert callback["total"]["allocation"]["kind"] == "unknown", callback
        assert callback["assuming"]["traversal"]["allocation"]["maxObjects"] == 0
        assert callback["traversal"]["stack"] == "constant"
        nested = self.compare("query", "memory", "Main.nested")
        assert nested["total"]["allocation"]["kind"] == "mayRepeat", nested
        flip = self.compare("query", "memory", "Main.flip")
        assert flip["assuming"]["total"]["allocation"]["maxObjects"] == 0, flip
        twice = self.compare("query", "memory", "Main.twice")
        assert twice["assuming"]["total"]["allocation"]["maxObjects"] == 0, twice
        mapped = self.compare("query", "memory", "Main.mapped")
        assert mapped["assuming"]["total"]["allocation"]["maxObjects"] == 0, mapped
        fold = self.compare("query", "memory", "Main.fold")
        assert fold["assuming"]["total"]["allocation"]["maxObjects"] == 0, fold
        generic = self.compare("query", "memory", "List.foldr")
        assert any(row["kind"] == "unknownCallback" and row["parameter"]["name"] == "f"
                   for row in generic["findings"]), generic
        tree = self.compare("query", "memory", "Dict.map")
        assert tree["conditions"][0]["kind"] == "uniqueGraph", tree
        assert tree["assuming"]["traversal"]["dataCells"]["maxObjects"] == 0
        assert tree["traversal"]["stack"] == "constant", tree
        assert tree["total"]["stack"] == "unknown", tree
        assert any(row["kind"] == "contextLoop" and row["symbol"] == "Dict.map"
                   for row in tree["findings"]), tree
        value = self.compare("query", "memory", "Main.value", "--explain")
        assert value["total"]["stack"] == "constant" and value["total"]["dataCells"]["kind"] == "mayRepeat"
        assert value["conditions"][0]["kind"] == "uniqueGraph"
        assert value["assuming"]["total"]["allocation"]["maxObjects"] == 0
        assert any(row["kind"] == "contextLoop" and "2 return points" in row["message"]
                   for row in value["findings"]), value
        assert any(row["kind"] == "stackContexts" and row["bytes"] == 768 and "32" in row["message"]
                   for row in value["findings"]), value
        leaves = self.compare("query", "memory", "Main.leaves", "--explain")
        assert any(row["kind"] == "contextLoop" and "one return point" in row["message"]
                   and "running Int total" in row["message"] for row in leaves["findings"]), leaves
        search = self.compare("query", "memory", "Main.search", "--explain")
        assert search["total"]["stack"] == "unknown" and search["traversal"]["stack"] == "constant"
        assert any(row["kind"] == "contextLoop" and "one return point" in row["message"]
                   for row in search["findings"]), search
        combine = self.compare("query", "memory", "Main.reduce", "--explain")
        assert combine["total"]["stack"] == "unknown" and combine["traversal"]["stack"] == "constant"
        assert combine["conditions"][0]["parameter"] == {"name": "t", "index": 2}
        assert any(row["kind"] == "unknownCallback" and row["parameter"]["name"] == "op"
                   for row in combine["findings"]), combine
        rose = self.compare("query", "memory", "Main.size", "--explain")
        assert rose["total"]["stack"] == "constant" and rose["assuming"]["total"]["allocation"]["maxObjects"] == 0
        assert any(row["kind"] == "contextLoop" and "2 mutually recursive" in row["message"]
                   for row in rose["findings"]), rose
        assert all(row["kind"] != "stackContexts" for row in rose["findings"]), rose
        length = self.compare("query", "memory", "Array.length")
        assert length["total"]["allocation"]["maxObjects"] == 0
        cleanup = self.compare("query", "memory", "Main.clean")
        assert cleanup["total"]["allocation"]["kind"] == "unknown"
        assert cleanup["traversal"]["allocation"]["maxObjects"] == 0
        assert any(row["kind"] == "unknownCallback" and row["parameter"]["name"] == "f"
                   for row in cleanup["findings"]), cleanup
        known = self.compare("query", "memory", "Main.allocating")
        assert known["total"]["dataCells"]["maxObjects"] == 1, known
        assert known["traversal"]["dataCells"]["maxObjects"] == 0
        alias = self.compare("query", "memory", "Main.alias")
        assert alias["assuming"] is None and any(row["kind"] == "retainedInput"
                                                 for row in alias["findings"]), alias
        assert self.compare("query", "memory", "Main.answer")["entry"] == "initializer"
        assert self.compare("query", "memory", "Main.absent", code=1)["error"]
        assert self.invoke("query", "memory", code=2).stderr
        human = self.invoke("query", "memory", "List.singletons", "--message-format=human", "--explain")
        assert b"List.singletons" in human.stdout and b"24 B" in human.stdout and b"[x]" in human.stdout
        assert self.source.read_text(encoding="utf-8") == source
        pid = self.pid()
        write(self.source, source.replace("value a - value b", "value a - value a"))
        rejected = self.compare("query", "memory", "Main.value", "--explain")
        assert rejected["total"]["stack"] == "mayGrow"
        assert any(row["kind"] == "contextRejected" and "still needed" in row["message"]
                   for row in rejected["findings"]), rejected
        write(self.source, source.replace("search p a || search p b", "search p a || search p a"))
        repeated = self.compare("query", "memory", "Main.search", "--explain")
        assert repeated["traversal"]["stack"] == "mayGrow" and repeated != search
        write(self.source, source.replace("size t + forest rest", "size t + size t + forest rest"))
        duplicate = self.compare("query", "memory", "Main.size", "--explain")
        assert duplicate["total"]["stack"] == "mayGrow" and duplicate != rose
        write(self.source, source.replace("let reverse xs = List.reverse xs", "let reverse xs = [xs]"))
        edited = self.compare("query", "memory", "Main.reverse")
        assert edited["total"]["allocation"]["maxObjects"] == 1 and not edited["conditions"]
        write(self.source, source)
        assert self.compare("query", "memory", "Main.reverse", "--explain") == reverse
        assert self.compare("query", "memory", "Main.value", "--explain") == value
        assert self.compare("query", "memory", "Main.search", "--explain") == search
        assert self.compare("query", "memory", "Main.size", "--explain") == rose
        assert self.pid() == pid

    def standard_memory(self):
        write(self.source, "module Main\npublic f : Int -> Int\nlet f n = n\n")
        result = self.compare("query", "memory", "--std")
        assert result["schemaVersion"] == 1
        rows = result["functions"]
        names = [row["target"]["path"] for row in rows]
        assert names == sorted(set(names))
        assert all(row["target"]["visibility"] == "public" and row["target"]["span"]["file"].startswith("<std>/")
                   for row in rows)
        assert {"List.reverse", "List.map", "Array.length", "Prelude.|>"} <= set(names)
        assert not {"Main.f", "List.reverseOnto", "Prelude.defaultRuntime"}.intersection(names)
        assert all("findings" not in row and "truncated" not in row for row in rows)

        def zero(report, key):
            return report[key]["allocation"] == {"kind": "zero", "maxObjects": 0}

        counts = {"functions": len(rows), "zero": 0, "conditionalZero": 0, "traversalOnlyZero": 0}
        for row in rows:
            conditional = row["assuming"] or row
            if zero(row, "total"):
                counts["zero"] += 1
            elif zero(conditional, "total"):
                counts["conditionalZero"] += 1
            elif zero(row, "traversal") or zero(conditional, "traversal"):
                counts["traversalOnlyZero"] += 1
        assert result["summary"] == counts
        detail = json.loads(self.invoke("query", "memory", "--std", "--explain").stdout)
        assert detail["summary"] == counts
        by_name = {r["target"]["path"]: r for r in detail["functions"]}
        for name, kind in (("Bytes.toString", "uniqueBuffer"), ("Bytes.fromString", "uniqueInlineString")):
            row = by_name[name]
            assert row["total"]["allocation"]["maxObjects"] == 1, row
            assert [c["kind"] for c in row["conditions"]] == [kind] and zero(row["assuming"], "total")
        fields = by_name["Headers.fromList"]
        assert fields["total"]["allocation"]["maxObjects"] == 1 and fields["total"]["dataCells"]["maxObjects"] == 0
        assert any(site["kind"] == "nativeResult" and "fai_text_pairs_from_list" in site["message"]
                   for site in fields["findings"]), fields
        assert by_name["Headers.toList"]["total"]["dataCells"]["kind"] == "mayRepeat"
        parts = by_name["Path.components"]["total"]
        assert parts["allocation"]["kind"] == "mayRepeat" and parts["dataCells"]["maxObjects"] == 0
        single = json.loads(self.invoke("query", "memory", "List.reverse", "--explain").stdout)
        assert detail["compiler"] == result["compiler"] == single["compiler"]
        reverse = detail["functions"][names.index("List.reverse")]
        assert reverse == {k: v for k, v in single.items() if k not in ("schemaVersion", "compiler", "entry")}
        human = self.invoke("query", "memory", "--std", "--message-format=human").stdout.decode()
        assert f"{len(rows)} public standard-library functions" in human
        assert "List.reverse:" in human and "uniqueSpine(1)" in human
        assert self.invoke("query", "memory", "List.map", "--std", code=2).stderr
        write(self.source, "module Main\nlet broken = ?\n")
        assert json.loads(self.invoke("query", "memory", "--std").stdout) == result

    def parallel(self):
        write(self.source, HELLO)
        self.env["FAI_DAEMON_TEST_HOLD_MS"] = "400"
        self.invoke("daemon", "start")
        expected = self.invoke("check", "--no-examples", "--message-format=json", "--no-daemon")
        with ThreadPoolExecutor(max_workers=4) as workers:
            commands = [workers.submit(self.invoke, "check", "--no-examples", "--message-format=json")
                        for _ in range(4)]
            for result in commands:
                assert result.result().stdout == expected.stdout
        assert int(re.search(r"peak concurrency: (\d+)", self.status())[1]) >= 2

    def retire_workers(self):
        temp = self.root / "compiler-temp"
        temp.mkdir()
        self.env.update(TMPDIR=str(temp), TMP=str(temp), TEMP=str(temp))
        write(self.source, HELLO)
        self.invoke("check", "--no-examples")
        self.invoke("--no-local", "check", "--no-examples")
        folders = [path for path in temp.iterdir() if (path / "work").is_dir()]
        assert len(folders) == 2, folders
        assert b"stopped" in self.stop()
        assert not any(path.exists() for path in folders), folders

    def replacement(self):
        good = "module Main\n// λ\nlet answer = 1234\n"
        bad = good.replace("1234", "oops")
        write(self.source, good)
        assert self.compare("check", "--no-examples")["ok"]
        pid = self.pid()
        initial = self.source.stat()

        def replace(text):
            staged = self.workspace / "replacement"
            write(staged, text)
            os.utime(staged, ns=(initial.st_atime_ns, initial.st_mtime_ns))
            staged.replace(self.source)
            current = self.source.stat()
            assert (initial.st_size, initial.st_mtime_ns) == (current.st_size, current.st_mtime_ns)

        replace(bad)
        issue, = self.compare("check", "--no-examples", code=1)["diagnostics"]
        assert issue["code"] == "FAI2001" and issue["primary"]["byteStart"] == bad.encode().index(b"oops")
        replace(good)
        assert self.compare("check", "--no-examples")["ok"] and self.pid() == pid

    def large_report(self):
        write(self.source, HELLO)
        self.invoke("daemon", "start")
        pid = self.pid()
        text = "module Main\n" + "".join(f"let value{i} = missing{i}\n" for i in range(420))
        write(self.source, text)
        report = self.compare("check", "--no-examples", code=1)
        assert len(report["diagnostics"]) == 420 and len(json.dumps(report)) > 65536
        assert self.pid() == pid

    def supervised(self):
        write(self.source, HELLO)
        build = json.loads(self.invoke("build-info").stdout)
        with self.spawn("__daemon-serve", "--message-format=json") as server:
            read = lines(server.stdout)
            started = json.loads(read())
            assert started == {"schemaVersion": 1, "pid": server.pid, "compilerBuildId": build["toolBuildId"]}
            assert self.pid() == server.pid
            self.invoke("check", "--no-examples")
            assert self.pid() == server.pid
            self.stop()
            assert server.wait(timeout=30) == 0 and read() is None

    def tap(self):
        write(self.source, HELLO)
        with self.spawn("daemon", "tap") as tap:
            notice, frame = lines(tap.stderr), lines(tap.stdout)
            assert b"tapping daemon traffic" in notice()
            log = self.root / "protocol.log"
            self.invoke("check", "--no-examples", "--protocol-log", log)
            expected = [("->", "Initialize"), ("<-", "Result"), ("->", "Command"), ("<-", "Result")]
            trace = log.read_text(encoding="utf-8").splitlines()
            assert len(trace) == len(expected), trace
            for logged, (direction, key) in zip(trace, expected, strict=True):
                line = frame().decode()
                connection, arrow, body = line.split(" ", 2)
                assert connection.startswith("#") and arrow == direction and key in json.loads(body), line
                assert logged.startswith(arrow + " ") and json.loads(logged[3:]) == json.loads(body)
            self.stop()
            assert tap.wait(timeout=20) == 0

    def idle(self):
        self.env.update(FAI_DAEMON_IDLE_TIMEOUT="1", FAI_DAEMON_TEST_HOLD_MS="1600")
        write(self.source, HELLO)
        self.invoke("check", "--no-examples")
        self.pid()
        with self.spawn("daemon", "tap") as tap:
            assert b"tapping daemon traffic" in lines(tap.stderr)()
            assert tap.wait(timeout=20) == 0
            assert tap.stdout.read() == b""
        assert "no daemon running" in self.status()

    def duplex(self):
        write(self.source, ECHO)
        with self.spawn("run", "Main.fai") as process:
            read = lines(process.stdout)
            for line in ("hello", "second🌍", ""):
                process.stdin.write((line + "\n").encode())
                process.stdin.flush()
                assert read() == line.encode()
            process.stdin.close()
            assert process.wait(timeout=20) == 0
        data = (("x" * 8191 + "🌍\n") * 64 + "zażółć\nlast").encode()
        direct = self.invoke("--no-daemon", "run", "Main.fai", data=data)
        assert self.invoke("run", "Main.fai", data=data).stdout == direct.stdout == data + b"\n"
        assert not self.invoke("run", "Main.fai").stdout
        write(self.source, HELLO)
        with self.spawn("run", "Main.fai") as process:
            assert process.wait(timeout=20) == 0 and process.stdout.read() == b"hello\n"

    def timeout(self):
        self.env["FAI_RUN_TIMEOUT_MS"] = "500"
        write(self.source, """module Main
spin : Int -> Int
let spin n = spin n
public main : Runtime -> Unit / { Console }
let main r = r.console.writeLine (Int.toString (spin 0))
""")
        with self.spawn("run", "Main.fai") as process:
            assert process.wait(timeout=30) == 124
        pid = self.pid()
        write(self.source, HELLO.replace('"hello"', "1"))
        assert b"FAI3" in self.invoke("run", "Main.fai", code=4).stderr
        write(self.source, HELLO)
        assert self.invoke("check", "--no-examples").returncode == 0
        assert self.pid() == pid

    def streamed_test(self):
        info = json.loads(self.invoke("build-info").stdout)
        if not info["debugAssertions"]:
            return
        gate = self.root / "continue"
        self.env["FAI_TEST_EVENT_GATE"] = str(gate)
        source = "module Main\nexample: true\nforall n: 1 / (n - n) = 0\nexample: true\n"
        for mode in (["--no-daemon"], []):
            write(self.source, source)
            gate.unlink(missing_ok=True)
            with self.spawn("test", *mode, "Main.fai") as process:
                read = lines(process.stdout)
                try:
                    assert read().startswith(b"running 3 contracts")
                    first = next(line for line in iter(read, None) if b" ... " in line)
                    assert first.endswith(b"... ok") and process.poll() is None
                    if not mode:
                        write(self.source, "// 🌍 inserted\n\n\n" + source)
                        self.invoke("check", "--no-examples", "Main.fai")
                finally:
                    write(gate, "release")
                assert process.wait(timeout=40) == 1
                rest = list(iter(read, None))
                events = [line for line in rest if line.startswith(b"test ") and b" ... " in line]
                assert len(events) == 2 and events[0].endswith(b"... CRASHED") and events[1].endswith(b"... ok"), rest
                assert b"Main.fai:3:1" in b"\n".join(rest)
                assert b"2 passed; 0 failed; 1 crashed" in b"\n".join(rest)

    def disconnect(self):
        write(self.source, """module Main
public main : Runtime -> Unit / { Console, Clock, Net }
let main r =
  match r.net.listen 0 with
  | Err error -> r.console.writeLine error
  | Ok listener ->
    let _ = r.console.writeLine (Int.toString (r.net.localPort listener))
    let _ = r.clock.sleep 60000
    r.console.writeLine (Int.toString (r.net.localPort listener))
""")
        with self.spawn("run", "Main.fai") as process:
            port = int(lines(process.stdout)())
            process.kill()
        for _ in range(12):
            self.pid()
            with socket.socket() as probe:
                try:
                    probe.bind(("127.0.0.1", port))
                    return
                except OSError:
                    pass
        raise AssertionError("orphaned run worker still holds the port")

    def lost_run(self):
        counter = self.root / "marker"
        write(self.source, """module Main
public main : Runtime -> Unit / { Console, FileSystem }
let main r =
  let path = Result.withDefault Path.empty (Path.fromString COUNTER)
  let previous = Result.withDefault "" (r.fs.readFile path)
  let _ = r.fs.writeFile path (previous ++ "x")
  let _ = r.console.writeLine "READY"
  let _ = r.console.readLine ()
  ()
""".replace("COUNTER", json.dumps(str(counter), ensure_ascii=False)))
        with self.spawn("run", "Main.fai") as process:
            assert lines(process.stdout)() == b"READY" and counter.read_bytes() == b"x"
            self.stop()
            assert process.wait(timeout=30) == 3
            message = process.stderr.read()
            assert b"FAI0008" in message and b"command was not restarted" in message
            assert counter.read_bytes() == b"x"

    def lost_test(self):
        counter = self.root / "count"
        gate = self.root / "gate"
        source = """module Main
let marker = Result.withDefault Path.empty (Path.fromString COUNTER)
let gate = Result.withDefault Path.empty (Path.fromString GATE)
record : Test.Context -> Test.Check / { FileSystem }
let record ctx =
  let old = Result.withDefault "" (ctx.runtime.fs.readFile marker)
  let _ = ctx.runtime.fs.writeFile marker (old ++ "x")
  Test.pass
hold : Test.Context -> Int -> Test.Check / { FileSystem, Clock }
let hold ctx n =
  if n = 0 then Expect.fail "missing gate"
  else if Result.isOk (ctx.runtime.fs.readFile gate) then Test.pass
  else
    let _ = ctx.runtime.clock.sleep 20
    hold ctx (n - 1)
tests : Test.Suite Test.Context { FileSystem, Clock }
let tests = Test.describe "effects" [Test.test "record" record, Test.test "hold" (fun ctx -> hold ctx 1500)]
"""
        write(self.source, source.replace("COUNTER", json.dumps(str(counter), ensure_ascii=False))
              .replace("GATE", json.dumps(str(gate), ensure_ascii=False)))
        report = self.workspace / "cases.xml"
        with self.spawn("test", "Main.fai", "--junit", "cases.xml") as process:
            read = lines(process.stdout)
            first = next(line for line in iter(read, None) if b"effects::record" in line)
            assert first.endswith(b"... ok") and counter.read_bytes() == b"x"
            try:
                self.stop()
            finally:
                write(gate, "finish")
            assert process.wait(timeout=40) == 3
            assert counter.read_bytes() == b"x" and b"FAI0008" in report.read_bytes()
            assert int(ET.parse(report).getroot().attrib["errors"]) >= 1

    def fallback(self):
        if os.name != "nt":
            write(self.source, HELLO)
            blocked = self.root / "blocked"
            write(blocked, "ordinary file")
            output = self.invoke("run", "Main.fai", FAI_RUNTIME_DIR=str(blocked))
            assert b"running in-process" in output.stderr and output.stdout == b"hello\n"

    def memory_limit(self):
        if os.name != "nt":
            return
        self.env["FAI_RUN_AS_BYTES"] = str(128 << 20)
        write(self.source, """module Main
let build n acc = if n = 0 then acc else build (n - 1) (n :: acc)
public main : Runtime -> Unit / { Console }
let main r = r.console.writeLine (Int.toString (List.length (build 100000000 [])))
""")
        self.invoke("daemon", "start")
        pid = self.pid()
        proc = subprocess.run(self.command("run", "Main.fai"), env=self.env, capture_output=True, timeout=60)
        assert proc.returncode not in (0, 124), proc
        assert self.pid() == pid
        self.invoke("check", "--no-examples")


CASES = ("revisions", "replacement", "memory_query", "standard_memory", "parallel", "retire_workers", "large_report", "tap", "idle",
         "duplex", "timeout", "streamed_test", "disconnect", "lost_run", "lost_test", "fallback",
         "memory_limit", "supervised")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, required=True)
    parser.add_argument("--only", choices=CASES)
    args = parser.parse_args()
    for name in ([args.only] if args.only else CASES):
        with tempfile.TemporaryDirectory(prefix="fai-daemon-") as root, \
                tempfile.TemporaryDirectory(prefix="fai-rt-", dir="/tmp" if os.name != "nt" else None) as endpoint:
            daemon = Daemon(args.fai.resolve(), Path(root).resolve(), Path(endpoint))
            try:
                getattr(daemon, name)()
                print("Daemon:", name, "passed", flush=True)
            finally:
                daemon.cleanup()


if __name__ == "__main__":
    main()
