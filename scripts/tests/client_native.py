#!/usr/bin/env python3
"""Verify the system linker, native library loading, application arguments and published reports."""

import argparse
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

from client_packages import Project, package, write


FIXTURES = Path(__file__).parent / "fixtures"
SUFFIX = ".exe" if os.name == "nt" else ""


def checked(args, cwd, env):
    result = subprocess.run(args, cwd=cwd, env=env, capture_output=True, timeout=120)
    assert result.returncode == 0, (args, result.returncode, result.stdout[:1500], result.stderr[:1500])
    return result.stdout


def foreign(test):
    location = test.root / "foreign calls"
    location.mkdir()
    shutil.copyfile(FIXTURES / "ForeignCalls.fai", location / "Main.fai")
    shutil.copyfile(FIXTURES / "ForeignCalls.c", location / "fixture.c")
    write(location / "Helper.fai", "module Helper\npublic apply : ('a -> 'b / 'e) -> 'a -> 'b / 'e\nlet apply f x = f x\n")
    cc = os.environ.get("CC", "cl" if os.name == "nt" else "cc")
    obj = "fixture.obj" if os.name == "nt" else "fixture.o"
    if os.name == "nt":
        shared = [cc, "/nologo", "/LD", "fixture.c", "/link", "/OUT:fixture.dll"]
        static = [cc, "/nologo", "/c", "fixture.c", f"/Fo{obj}"]
    else:
        darwin = sys.platform == "darwin"
        library = "libfixture.dylib" if darwin else "libfixture.so"
        shared = [cc, "-dynamiclib" if darwin else "-shared", "-fPIC", "fixture.c", "-o", library]
        static = [cc, "-c", "-fPIC", "fixture.c", "-o", obj]
    checked(shared, location, test.env)
    write(location / "fai.toml", '[native]\nlibrary-dirs=["."]\nlibraries=["fixture"]\n')
    expected = ("42\n42\n2.5\nfalse\ncafé\0😀\nhello\nowned buffer\n17\n42\nunit\n42\n"
                "\n0,1,0,255\n255,254,128,0\n255,254,128,0\n30,40,50\n30,40,50\n30,40,50\n\n\n\n\n"
                "4:ff\nhi\n20480:2136064:20484:2447694\n26224\n").encode()
    assert checked([test.client, "--no-daemon", "-C", location, "run", "Main.fai"], location, test.env) == expected
    checked(static, location, test.env)
    write(location / "fai.toml", f'[native]\nobjects=["{obj}"]\n')
    binary = location / ("foreign program" + SUFFIX)
    test.run(location, "build", "Main.fai", "--out", binary)
    assert checked([binary], location, test.env) == expected


def arguments(test):
    location = test.root / "args"
    source = "module Main\npublic main : Runtime -> Unit / { Console, Env }\nlet main r =\n" \
             "  let args = r.env.args ()\n  r.console.writeLine (Int.toString (List.length args) ++ \":\" ++ String.join \"|\" args)\n"
    write(location / "Main.fai", source)
    mixed = ["hello world", "", "café😀", "--help", "--", '"quoted"', "line\nbreak"]
    binary = location / ("args" + SUFFIX)
    result = test.run(location, "build", "Main.fai", "--out", location / "args")
    assert Path(result["artifact"]) == binary and binary.is_file(), result
    root = [test.client, "-C", location]

    def daemon():
        status = checked([*root, "daemon", "status"], location, test.env)
        assert status.startswith(b"daemon running: pid "), status
        return status.partition(b",")[0]

    try:
        previous = None
        for args in [mixed, []]:
            expected = f"{len(args)}:{'|'.join(args)}\n".encode()
            assert checked([binary, *args], location, test.env) == expected
            for mode in ([], ["--no-daemon"]):
                assert checked([*root, *mode, "run", "Main.fai", "--", *args], location, test.env) == expected
            current = daemon()
            assert previous is None or previous == current
            previous = current
        write(location / "Main.fai", source.replace("Console, Env", "Console, Concurrency, Env").replace(
            "r.env.args ()", "r.concurrency.scope (fun n -> r.concurrency.await (r.concurrency.spawn n (fun _ -> r.env.args ())))"))
        assert checked([*root, "run", "Main.fai", "--", *mixed], location, test.env) == \
            f"{len(mixed)}:{'|'.join(mixed)}\n".encode()
        assert daemon() == previous
    finally:
        checked([*root, "daemon", "stop"], location, test.env)
    if os.name != "nt":
        result = subprocess.run([test.client, b"\xff"], env=test.env, capture_output=True, timeout=30)
        assert result.returncode == 2 and b"UTF-8" in result.stderr, result
        assert checked([binary, b"\xff"], location, test.env) == "1:�\n".encode()


def foreground(test):
    if os.name == "nt":
        return
    location = test.root / "interactive"
    write(location / "Main.fai", """module Main
public type App = { console : Console, system : SystemHost.System }
let runtime = { console = stdConsole, system = SystemHost.native }
public main : App -> Unit / { Console, SystemHost.System }
let main app =
  let _ = app.console.writeLine (Int.toString (app.system.pid ()))
  match app.console.readLine () with
  | Ok (Some line) -> app.console.writeLine line
  | _ -> app.console.writeLine "missing input"
""")
    # Observe the actual worker while it waits for keyboard input. A new
    # process group here would be stopped by a controlling terminal.
    with subprocess.Popen([test.client, "--no-daemon", "run", "Main.fai"], cwd=location, env=test.env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          start_new_session=True) as child:
        try:
            assert select.select([child.stdout], [], [], 90)[0], "missing interactive worker"
            worker = int(child.stdout.readline())
            group = os.getpgid(worker)
            stdout, stderr = child.communicate(b"hello\n", timeout=30)
            assert group == child.pid, (child.pid, worker, group)
            assert (child.returncode, stdout, stderr) == (0, b"hello\n", b""), (child.returncode, stdout, stderr)
        finally:
            if child.poll() is None:
                child.kill()


def projects(test):
    location = test.root / "projects"
    write(location / "fai.toml", package("library"))
    write(location / "src/Library.fai", "module Library\npublic value : Int\nlet value = 42\n")
    assert test.run(location, "build")["artifacts"] == []
    text = package("demo", extra="# λ\nfai-version = '^9.9.9'\n")
    write(location / "fai.toml", text)
    before = (location / "fai.lock").read_bytes()
    issue = test.issue(location, "FAI0809", "check", "--offline")[0]
    start = text.encode().index(b"'^9.9.9'")
    assert issue["primary"]["file"] == "fai.toml"
    assert (issue["primary"]["byteStart"], issue["primary"]["byteEnd"]) == (start, start + len("'^9.9.9'"))
    assert (location / "fai.lock").read_bytes() == before
    entries = ("first", "second")
    write(location / "fai.toml", package("app", extra="".join(
        f"[[bin]]\nname = '{name}'\npath = 'bin/{name}.fai'\n" for name in entries)))
    for name in entries:
        write(location / f"bin/{name}.fai", "module Main\npublic main : Runtime -> Unit / { Console }\n"
              f'let main r = r.console.writeLine "{name}"\n')
    artifacts = test.run(location, "build")["artifacts"]
    assert len(artifacts) == len(set(artifacts)) == 2
    assert sorted(checked([path], location, test.env).decode().strip() for path in artifacts) == list(entries)
    assert test.run(location, "run", "--bin", "second", machine=False) == "second"


def reports(test):
    folder = test.root / "reports"
    file = folder / "Main.fai"
    xml = folder / "out/report.xml"

    def collect(source, args, exit_code, counts):
        write(file, "module Main\n" + source)
        result = test.run(folder, "test", "--junit", xml, *args, code=exit_code)
        assert b"\x1b" not in xml.read_bytes()
        root = ET.parse(xml).getroot()
        assert tuple(int(root.attrib[name]) for name in ["tests", "failures", "errors"]) == counts, root.attrib
        assert len(root.findall(".//testcase")) == counts[0]
        return result, root

    report, doc = collect("forall n: n = n\n", ["--seed=-7", "--count=12", "--max-size=8"], 0, (1, 0, 0))
    assert report["passed"] == 1
    properties = {item.attrib["name"]: item.attrib["value"] for item in doc.findall(".//property")}
    assert dict(seed="-7", trials="12", maxSize="8").items() <= properties.items()
    collect("forall n: n = n + 1\nforall n: 1 / (n - n) = 0\nexample: true\n", [], 1, (3, 1, 1))
    assert "counterexample: n = 0" in xml.read_text(encoding="utf-8")
    collect("example: true\n", ["missing.fai"], 3, (1, 0, 1))
    assert "missing.fai" in xml.read_text(encoding="utf-8")
    collect("forall f: call f\ncall : (Int -> Int) -> Bool\nlet call f = f 0 = 0\n", [], 1, (1, 0, 1))
    collect("example: true\n", ["--match=absent"], 0, (0, 0, 0))
    xml.unlink()
    write(xml / "keep", "keep")
    assert test.run(folder, "test", "--junit", xml, code=3)["ok"]
    assert (xml / "keep").read_bytes() == b"keep"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", type=Path, required=True)
    args = parser.parse_args()
    # A macOS temporary workspace can already fill a Unix socket address.
    # Keep the workspace intact and independently exercise the compact name
    # at the 103-byte limit, including a multibyte directory component.
    with tempfile.TemporaryDirectory(prefix="fai-native-") as root, \
            tempfile.TemporaryDirectory(prefix="fai-rt-", dir="/tmp" if os.name != "nt" else None) as endpoint:
        test = Project(args.fai.resolve(), Path(root).resolve())
        if os.name != "nt":
            prefix = endpoint + "/λ"
            remaining = 103 - len(os.fsencode(prefix + "/fai/" + "0" * 32 + ".sock"))
            assert remaining >= 0
            test.env["FAI_RUNTIME_DIR"] = prefix + "x" * remaining
        for case in (foreign, arguments, foreground, projects, reports):
            case(test)
            print("Native integration:", case.__name__, "passed", flush=True)


if __name__ == "__main__":
    main()
