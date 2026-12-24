"""Exercise a relocated candidate and the independent Rust client on the same inputs."""

from collections import Counter
import difflib
from functools import cache
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import tomllib
import xml.etree.ElementTree as xml

import bootstrap_editor
from bootstrap_native import check, query_work
import bootstrap_rebuild as rebuild
import compiler


SUFFIX = ".exe" if os.name == "nt" else ""
PACKAGE_ROOT = compiler.ROOT / "packages"

ARITHMETIC = """module Arithmetic

/// Increment λ.
public inc : Int -> Int
let inc x = x + 1
example: inc 1 = 2
forall x: inc x = x + 1

module Nested =
  public sum : Int -> Int -> Int
  let sum left right = left + right

public log : Console -> String -> Unit / { Console }
let log c s = c.writeLine s
"""

CLIENT = """module Client

let twice n = Arithmetic.inc (Arithmetic.inc n)

let answer = twice 40

let report c = Arithmetic.log c "ok"

let combine a b c d e f g h = a + b + c + d + e + f + g + h
"""

ENTRY = """module Main

public main : Runtime -> Unit / { Console, Env }
let main rt =
  let args = String.join ":" (rt.env.args ())
  rt.console.writeLine (Int.toString (Arithmetic.inc 41) ++ ":" ++ args)
"""

ENTRY_ALIAS = """module Main
let runtime = { a = true, console = stdConsole, z = "extra" }
go : { console : Console | _ } -> Unit / { Console }
let go r = r.console.writeLine "entry"
public main : { console : Console | _ } -> Unit / { Console }
let main = go
"""

ENTRY_ERRORS = {
    "absent": ("let other x = x", "FAI0004"),
    "scalar": ("public main : Int\nlet main = 42", "FAI0007"),
    "result": ("public main : Runtime -> Int\nlet main r = 42", "FAI0007"),
    "arguments": ("public main : Runtime -> Int -> Unit\nlet main r n = ()", "FAI0007"),
    "builder": ("let runtime x = defaultRuntime\npublic main : Runtime -> Unit\nlet main r = ()", "FAI0007"),
    "custom": ("let runtime = 0\npublic main : Runtime -> Unit\nlet main r = ()", "FAI0007"),
    "default": ("public main : String -> Unit\nlet main text = ()", "FAI0007"),
}

CASES = """module Cases

tests : Test.Suite Test.Context { }
let tests = Test.describe "arithmetic" [
  Test.test "λ: one" (fun _ -> Expect.equal Int.toString 42 (Arithmetic.inc 41)),
  Test.skip "not selected" (Test.test "later" (fun _ -> Expect.fail "unreachable")),
  Test.property "identity" Test.int (fun n -> Expect.equal Int.toString n n)
]
"""

SLOW_DISCOVERY = """module Cases
spin : Int -> Test.Suite Test.Context { }
let spin i = if i < 0 then Test.describe "never" [] else spin (i + 1)
tests : Test.Suite Test.Context { }
let tests = spin 0
"""

SLOW_CASE = """module Cases
body : Test.Context -> Test.Check / { Clock }
let body ctx =
  let _ = ctx.runtime.clock.sleep 60000
  Test.pass
release : Test.Context -> Result Unit String / { Console }
let release ctx =
  let _ = ctx.runtime.console.writeLine "RELEASED"
  Err "cleanup failed"
tests : Test.Suite Test.Context { Clock, Console, Concurrency }
let tests = Test.describe "deadline" [
  Test.bracket (fun ctx -> Ok ctx) release (Test.test "slow" body),
  Test.test "operation" (fun _ -> Test.error "application deadline timed out"),
  Test.test "next" (fun _ -> Test.pass)
]
"""

ACTIVE = """module Active

example: 1 + 1 = 2

tests : Test.Suite Test.Context { Net }
let tests = Test.describe "running" [
  Test.test "receive" receive,
  Test.test "old failure" (fun _ -> Expect.equal Int.toString 41 42)
]

receive : Test.Context -> Test.Check / { Net }
let receive context =
  let net = context.runtime.net
  match net.connect "127.0.0.1" PORT with
  | Err why -> Expect.fail why
  | Ok connection ->
    let response = net.recv connection 1
    let _ = net.close connection
    match response with
    | Ok data -> Expect.equal Int.toString 1 (Bytes.length data)
    | Err why -> Expect.fail why
"""

LIBRARIES = """module Main

import encoding.Base64 as Transport
import semver.Semver as Version

let value =
  match Version.parse "1.2.3-rc.1+build" with
  | Ok version -> Version.toString version
  | Err _ -> "invalid version"

let query =
  match Url.parse "https://example.org/a?x=%CE%BB" with
  | Ok url -> Option.withDefault "missing" (Url.queryValue "x" url)
  | Err _ -> "bad URL"

let headers = Headers.fromList [("X-Name", "yes"), ("X-name", "later")]

let calendar =
  match DateTimeFormat.parseDate "yyyy-MM-dd" "2024-02-29" with
  | Some date -> DateTimeFormat.formatDate "dd/MM/yyyy" date
  | None -> "invalid date"

let probe =
  let result = RegexEngine.slice "Aé🙂B" 3 7
  let encoded = Transport.encode (Bytes.fromString "Fai!")
  let codec = CompressionEngine.create [| 1, 2, 6, 1024, 1024, 64, 1024, 16 |]
  let sum = List.foldl (+) 0 [10, 12, 20]
  let addHalf = (+) 0.5
  if sum = 42 && addHalf 1.5 = 2.0 && Result.isOk codec && result = Ok "🙂" && TextCells.width false "界" = 2 then
    encoded
  else
    "bad host"

public main : Runtime -> Unit / { Console }
let main rt =
  let response = Http.textResponse 200 value
  let body = Result.withDefault "bad stream" (Http.bodyText response.body)
  let field = Option.withDefault "missing" (Headers.get "x-name" headers)
  rt.console.writeLine (String.join ":" [body, query, field, calendar, probe])
"""

QUERIES = (
    ("symbols",), ("api", "Arithmetic"), ("def", "Arithmetic.inc"),
    ("type", "Client.fai:3:8"), ("docs", "Arithmetic.inc"), ("refs", "Arithmetic.inc"),
    ("outline", "Arithmetic"), ("callers", "Arithmetic.inc"), ("callees", "Client.twice"),
    ("dependents", "Arithmetic.inc", "--transitive"), ("caps", "Client.report"),
    ("search", "Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int"),
)

CAPABILITIES = """module Capabilities

module Inner =
  interface Sink = send : Int -> Unit
  write : Sink -> Unit
  let write sink = sink.send 1

let forward r = Inner.write r.sink

left : Console -> Unit / { Console }
let left c = c.writeLine "left"
right : Console -> Unit / { Console }
let right c = c.writeLine "right"
last : Console -> Unit / { Console }
let last c = c.writeLine "last"

let emit _ =
  let _ = right stdConsole
  let _ = left stdConsole
  let _ = last stdConsole
  right stdConsole

let visit _ = Async.iterConcurrent stdConcurrency (fun _ -> ()) [1, 2]
"""

ERRORS = {
    "unbound": ("let value = missing", ["FAI2001"]),
    "signature": ("public let f x = x + 1", ["FAI3003"]),
    "mismatch": ('public value : Int\nlet value = "abc"', ["FAI3004"]),
    "arithmetic-operand": ("let x = 1 + true", ["FAI3001"]),
    "boolean-operand": ("let x = 1 && true", ["FAI3001"]),
    "if-branches": ('let x = if true then 1 else "no"', ["FAI3001"]),
    "cons-tail": ("let xs = 1 :: [true]", ["FAI3001"]),
    "list-element": ("let xs = [1, true]", ["FAI3001"]),
    "application-shape": ("let x = 3 true false", ["FAI3001"]),
    "self-application": ("let f x = x x", ["FAI3002"]),
    "excessive-arguments": ("let f b = if b then 1 else 2\nlet x = f 0 false", ["FAI3001", "FAI3001"]),
    "rejected-initializer": ("let now = if true then stdClock.now () else false\n"
                             "use : Int -> Int\nlet use n = now + n", ["FAI3001", "FAI5001"]),
    "mutual-branches": ("let bad n = if n = 0 then 1 else next (n - 1)\n"
                        "let next n = if n = 0 then false else bad (n - 1)\n"
                        "let use n = bad n", ["FAI3001", "FAI3001"]),
    "function-equality": ("let x = 1 = (fun y -> y)", ["FAI3001", "FAI3006"]),
    "orphan": ("public missing : Int", ["FAI2005"]),
    "marker": ("public f : Int -> Int\ninternal let f x = x", ["FAI2009"]),
    "alternative": ("let f v = match v with | [x] | [] -> x | _ -> 0", ["FAI2025"]),
    "foreign-private": ('public foreign "host" tick : Unit -> Int / { Clock }', ["FAI2019"]),
    "foreign-effect": ('internal foreign "host" read : Int -> Int', ["FAI2019", "FAI5002"]),
    "foreign-arguments": ('foreign "host" read : Int -> List Bool -> Array Int', ["FAI5002", "FAI5003"]),
    "foreign-result": ('type External = Unit -> List String / { Console }\nforeign "host" read : External',
                       ["FAI5003"]),
    "interface-kind": ("interface Odd 'item = run : 'item -> Unit / 'item", ["FAI3019"]),
    "union-kind": ("type Bad 'a 'e = | Bad 'a 'e (Unit -> Unit / 'e)", ["FAI3019"]),
    "value-as-effect": ("interface Logger 'e = log : String -> Unit / 'e\n"
                        "useIt : Logger {} -> Logger Int -> Unit\nlet useIt a b = ()", ["FAI3020"]),
    "effect-as-value": ("interface Box 'a = read : Unit -> 'a\n"
                        "useIt : Box { Console } -> Unit\nlet useIt b = ()", ["FAI3020"]),
    "effect-argument": ("call : (Int -> Unit) -> Unit\nlet call f = ()\n"
                        'let bad = call (fun n -> stdConsole.writeLine "x")', ["FAI3001"]),
    "effect-handler": ("call : ((Int -> Unit / { Console }) -> Unit) -> Unit\nlet call h = ()\n"
                       "narrow : (Int -> Unit) -> Unit\nlet narrow f = ()\nlet bad = call narrow",
                       ["FAI3001"]),
    "record-pattern": ("f : { flag : Bool, other : Int } -> Int\nlet f x =\n  match x with\n"
                       "  | { flag = true } -> 1\n  | { unknown = false | _ } -> 2\n  | _ -> 0",
                       ["FAI3001", "FAI3001"]),
    "record-witness": ("let f r =\n  let p = { x = 1, y = 2 }\n  match p with\n  | { x } -> x",
                       ["FAI4001", "FAI3001"]),
    "task-witness": ("peek : Task Int -> Int\nlet peek t = match t with | TaskCell n -> n",
                     ["FAI4001", "FAI2012"]),
    "interface-projection": ("interface Box = get : Unit -> Int\n"
                             "take : Box -> Int\nlet take b = b.missing ()", ["FAI3014"]),
    "interface-extra": ("interface Box = get : Unit -> Int\n"
                        "let box = { Box with get () = 1, extra = true }", ["FAI3014"]),
    "interface-order": ("interface Pair =\n  z : Unit -> Int\n  a : Unit -> Int\n"
                        "let pair = { Pair with }", ["FAI3015"]),
    "interface-name": ("type Other = Int\nlet box = { Other with run x = 1 + true }",
                       ["FAI3016", "FAI3001"]),
    "interface-initializer": ("interface Service = run : Int -> Int\n"
                              "let service = { Service with run = true }", ["FAI3001"]),
    "integer": ("let x = 18446744073709551616", ["FAI1005"]),
    "intrinsic": ("let a = Prim.hash 42", ["FAI2014"]),
    "contract": ("example: 42", ["FAI3007"]),
    "contract-open-effect": ("forall f: f ()", ["FAI6004"]),
    "contract-clock": ('foreign "ready" ready : Unit -> Bool / { Clock }\nexample: ready ()', ["FAI6004"]),
    "contract-capability": ("example: const true stdConsole", ["FAI6004"]),
    "residual-result": ("type Packet 'e = | Empty | Delay (Unit -> Unit / 'e)\n"
                        "let make _ = Empty\n"
                        "let f r = if true then make () else Delay (fun _ -> stdConsole.writeLine \"go\")",
                        ["FAI3001"]),
    "interface-closure": ("public interface Factory = get : Unit -> (String -> Unit)\n"
                          "public f : Console -> Factory\nlet f c = { Factory with get u = c.writeLine }",
                          ["FAI5001"]),
    "interface-alias": ("public interface Logger 'e = log : String -> Unit / 'e\n"
                        "public f : Console -> Logger {}\nlet f c = { Logger with log = c.writeLine }",
                        ["FAI3004"]),
    "duplicate": ("let x = 1\nlet x = 2", ["FAI2004"]),
    "parse": ("let value = (", ["FAI1020", "FAI1020"]),
}

RELATED_ERRORS = {
    "module": ("module Same\nlet x = 1", "module Same\nlet y = 2", ["FAI2007", "FAI2007"]),
    "standard": ("module List\nlet bad = 99",
                 "module User\nmodule List =\n  let good = 42\nlet chosen = List.good", ["FAI2007"]),
    "opaque-constructor": ("module Provider\npublic opaque type T = | Hidden Int",
                           "module User\nlet read t = match t with | Provider.Hidden x -> x",
                           ["FAI4001", "FAI2018"]),
    "opaque-record": ("module Provider\npublic opaque type P = { x : Int, y : Int }",
                      "module User\npublic mk : Provider.P\nlet mk = { x = 1, y = 2 }", ["FAI3018"]),
}

PACKAGE_ERRORS = {
    "development": ("import fixture.Values as Data\nlet x = 0", "FAI2021"),
    "missing": ("import service.Missing\nlet x = 0", "FAI2022"),
    "conflict": ("import service.Facade as Answer\nlet x = 0", "FAI2023"),
    "internal": ("import service.Facade as F\nlet x = F.Numbers.privateValue", "FAI2020"),
    "constructor": ("import service.Facade as F\nlet x = F.Numbers.Seal 7", "FAI2020"),
    "alias": ("import service.Facade.Numbers as X\nlet x = X.privateValue", "FAI2020"),
    "member": ("import service.Facade as F\nlet x = F.Numbers.missing", "FAI2001"),
}


@cache
def projects():
    """Keep the lockfile's member paths and the CLI's package selectors distinct."""
    root = PACKAGE_ROOT
    members = tomllib.loads((root / "fai.toml").read_text(encoding="utf-8"))["workspace"]["members"]
    projects = {}
    for member in members:
        path = root / member / "fai.toml"
        package = tomllib.loads(path.read_text(encoding="utf-8"))["package"]
        name = package["name"]
        check(name not in projects, f"duplicate workspace package name: {name}")
        projects[name] = (member, package)
    check(members and len(members) == len(set(members)), "empty or duplicate workspace members")
    return projects


@cache
def catalog():
    """Select every published source library from the actual workspace."""
    libraries = {}
    for name, (member, package) in projects().items():
        if package.get("publish", True):
            source = package.get("source-dir", "src")
            check(any((PACKAGE_ROOT / member / source).rglob("*.fai")),
                  f"empty source library: {name}")
            libraries[name] = source
    check(libraries, "no published source libraries")
    return frozenset(member for member, _ in projects().values()), libraries


def required():
    return {
        "check-cold", "check", "query-absent", "query-moved", "diagnostic", "check-repaired",
        "callback-diagnostic", "callback-provisional", "callback-repaired", "callback-reverted",
        "caller-diagnostic", "caller-provisional", "caller-conflict",
        "caller-incomplete", "caller-repaired", "caller-reverted",
        *("preview-" + name for name, _, _ in PREVIEWS),
        "transfer-check", "transfer-forward", "transfer-execution",
        "outline-standard", "outline-path", "api-path", "type-module-position",
        "nested-without-root", "malformed-search", "caps-nested", "caps-order", "caps-reordered",
        "caps-through-standard", "caps-standard-callees", "caps-after-detail",
        "format-check", "format", "format-idempotent", "jit-daemon", "jit-cold", "build",
        "run-error-daemon", "run-error-cold", "build-error", "stdio-daemon", "stdio-cold",
        "entry-alias-jit", "entry-alias-aot", *("entry-error-" + name for name in ENTRY_ERRORS),
        "unrelated-check", "unrelated-jit", "unrelated-aot", "reached-error", "unrelated-again",
        "test-list", "test-pass", "test-human", "test-filter", "test-focus", "test-deny", "test-blocked",
        "test-crash", "test-property", "test-failure", "test-aliased-assertion", "junit-failure",
        "test-discarded", "test-discarded-list", "test-discarded-check", "test-discarded-repaired",
        "test-discovery-timeout", "test-cancellation",
        "test-active-edit", "test-active-repair",
        "headers-generated", "headers-shrink", "headers-custom", "headers-ambiguous",
        "headers-restored", "headers-internal", "test-nonfinite", "test-unsupported", "test-missing-arm",
        "pure-stream-check", "pure-stream-test",
        "example-failure", "skip-examples", "resolve", "package-check", "package-identity",
        "package-tests", "package-run", "package-build", "invalid-lock", "lock-repaired",
        "package-all-warnings", "package-warning-unlinked", "package-warning-forwarded",
        "package-warning-linked", "package-warning-restored", "package-warning-escaped",
        "package-warning-removed",
        "native-run", "native-build", "editor-utf-8", "editor-utf-16", "recovery",
        "libraries-check", "libraries-jit", "libraries-aot", "standard-docs", "standard-signature",
        "compiler-project", "compiler-tests", "compiler-query", "compiler-symbols", "compiler-edit-test",
        "compiler-package-build", "compiler-package-self-check", "compiler-query-work",
        "sample-check", "sample-format", "sample-stream", "sample-scopes", "sample-inner-callees",
        "sample-inner-refs", "sample-row-offsets", "sample-symbols", "sample-tests",
        "sample-foreign-outline",
        "store-symbols", "store-operators", "store-references", "store-jit", "store-aot", "store-tests",
        "catalog-resolve", "catalog-fold-effects", "catalog-producer-effects",
        *("catalog-" + name for name in catalog()[1]),
        *("catalog-member-" + name for name in projects()),
        *("query-" + query[0] for query in QUERIES),
        *("error-" + name for name in ERRORS),
        *("related-error-" + name for name in RELATED_ERRORS),
        *("package-error-" + name for name in PACKAGE_ERRORS),
    }


def write(path, source):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(source.encode("utf-8"))


def environment(folder):
    env = {**os.environ, "CARGO_HOME": str(folder / "no-cargo"), "RUSTUP_HOME": str(folder / "no-rust"),
           "FAI_HOME": str(folder / "home"), "FAI_TOOLCHAIN_DIR": str(folder / "toolchains"),
           "FAI_CACHE_DIR": str(folder / "cache"), "FAI_RUNTIME_DIR": str(folder / "sockets")}
    for key in ("FAI_TOOLCHAIN", "FAI_TOOLCHAIN_PROBE", "FAI_TOOLCHAIN_DISPATCHED",
                "FAI_REPORT_ALLOCATIONS", "FAI_COMPILER_CACHE"):
        env.pop(key, None)
    env["PATH"] = os.pathsep.join(part for part in env.get("PATH", "").split(os.pathsep)
                                  if ".cargo" not in part and ".rustup" not in part)
    return env


def equal(label, expected, observed):
    if expected == observed:
        return
    def lines(value):
        return json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2).splitlines()
    diff = difflib.unified_diff(lines(expected), lines(observed), "reference", "candidate", lineterm="")
    raise ValueError(f"{label} differs:\n" + "\n".join(diff)[:3200])


def normalize(row, command):
    """Execution duration is the only nondeterministic field in a test report."""
    version = 2 if command == "test" else 1
    check(row["schemaVersion"] == version, f"invalid public schema for {command}")
    if command == "test":
        check(isinstance(row.get("events"), list), "missing test events")
        duration = row["summary"].pop("elapsedMs")
        check(type(duration) is int and duration >= 0, "invalid test duration")
    return row


def junit(path):
    root = xml.parse(path).getroot()
    for node in root.iter():
        if "time" in node.attrib:
            check(float(node.attrib.pop("time")) >= 0, "invalid JUnit duration")
    return xml.tostring(root, encoding="unicode")


def process(args, cwd, env, status=0, stdin=None, timeout=300):
    result = subprocess.run(args, cwd=cwd, env=env, input=stdin, capture_output=True, timeout=timeout)
    check(result.returncode == status,
          f"{args}: expected {status}, got {result.returncode}: {result.stderr[-900:]!r} "
          f"{result.stdout[:1200]!r}")
    return result


class Clients:
    def __init__(self, reference, candidate, env, output):
        self.tools = (reference, candidate)
        self.env = env
        self.output = output
        self.observations = {}
        self.daemons = set()
        self.failures = {}

    def failed(self, label, reason):
        self.failures[label] = str(reason)
        rebuild.write(self.output / "failures.json", self.failures)
        print(f"  {label}: {reason}", file=sys.stderr, flush=True)

    def run(self, name, operation, project):
        """Keep independent observations available when one comparison fails."""
        try:
            operation(self, project)
        except (OSError, KeyError, ValueError, subprocess.SubprocessError) as error:
            self.failed(name, error)
        finally:
            self.stop()

    def verified(self):
        check(not self.failures, "failed native comparisons: " + ", ".join(self.failures))
        check(set(self.observations) == required(), "missing client observations")
        return self.observations

    def invoke(self, tool, project, args, *, direct=False, status=0, structured=True, frozen=False,
               timeout=300, env=None):
        check(env is None or direct, "worker options require an independent client process")
        flags = ["--no-local", "--frozen" if frozen else "--offline", "-C", project]
        if direct:
            flags.append("--no-daemon")
        else:
            self.daemons.add((tool, project))
        if structured:
            flags.append("--message-format=json")
        response = process([tool, *flags, *args], project, self.env if env is None else env,
                           status, timeout=timeout)
        notice = b"resolved selected dependency graphs offline\n" if args[0] == "resolve" else b""
        check(response.stderr.replace(b"\r\n", b"\n") == notice,
              f"{args} unexpected stderr: {response.stderr[:1000]!r}")
        if not structured:
            return response.stdout.decode().replace("\r\n", "\n")
        return normalize(json.loads(response.stdout), args[0])

    def pair(self, label, project, *args, **options):
        answers = [self.invoke(tool, project, args, **options) for tool in self.tools]
        self.record(label, answers)
        return answers[1]

    def record(self, label, answers):
        check(label not in self.observations, f"repeated observation {label}")
        rebuild.write(self.output / f"{label}.json", {"reference": answers[0], "candidate": answers[1]})
        try:
            equal(label, *answers)
        except ValueError as error:
            self.failed(label, error)
            return
        self.observations[label] = rebuild.digest(answers[1])
        print(f"  {label}: matched", flush=True)

    def status(self, project):
        pids = []
        for tool in self.tools:
            info = json.loads(process([tool, "build-info"], project, self.env).stdout)
            text = self.invoke(tool, project, ["daemon", "status"], structured=False)
            match = re.search(r"pid (\d+)", text)
            check(match and info["toolBuildId"] in text, "client did not find its own daemon")
            pids.append(int(match[1]))
        check(len(set(pids)) == 2, "different compiler builds shared a daemon")
        return pids

    def stop(self):
        for tool, project in sorted(self.daemons):
            subprocess.run([tool, "--no-local", "-C", project, "daemon", "stop"],
                           cwd=project, env=self.env, timeout=30, capture_output=True)
        self.daemons.clear()


def capability_queries(clients, project):
    """Order, graph reach and interface paths must survive edits and requests for more detail."""
    source = project / "Capabilities.fai"
    write(source, CAPABILITIES)

    def caps(label, name):
        return clients.pair(label, project, "query", "caps", "Capabilities." + name)["capabilities"]

    nested = caps("caps-nested", "forward")
    order = caps("caps-order", "emit")
    compact = caps("caps-through-standard", "visit")
    clients.pair("caps-standard-callees", project, "query", "callees", "Async.iterConcurrent")
    expanded = caps("caps-after-detail", "visit")
    write(source, CAPABILITIES.replace("right stdConsole\n  let _ = left", "left stdConsole\n  let _ = right"))
    reordered = caps("caps-reordered", "emit")
    check(nested == [
        {"name": "Inner.Sink", "type": "Inner.Sink", "origin": "transitive", "via": ["Inner.write"]},
        {"name": "sink", "type": "Inner.Sink", "origin": "parameter", "via": []},
    ], "nested capability paths changed")
    check(order == [{"name": "Console", "type": "Console", "origin": "transitive",
                     "via": ["last", "left", "right"]}]
          and reordered == [{**order[0], "via": ["last", "right", "left"]}],
          "a repeated reference changed the capability traversal")
    check(compact == expanded == [
        {"name": "Concurrency", "type": "Concurrency", "origin": "transitive",
         "via": ["iterConcurrent", "mapConcurrent", "mapConcurrentInScope"]},
    ], "standard capability dependencies depend on the previous editor request")


def callback_edits(clients, project):
    """Read types surviving a failed application without accepting the definition."""
    file = project / "Bad.fai"
    header = ('module Bad\nforeign "tick" tick : Unit -> Unit / { Clock }\n'
              "both : (Unit -> Unit / 'e) -> (Unit -> Unit / 'e) -> Unit / 'e\n"
              "let both a b = const (a ()) (b ())\nlet use k = both k ")
    broken = header + "(fun x -> const (k x) (tick ()))\n"
    write(file, broken)
    report = clients.pair("callback-diagnostic", project, "check", "--no-examples", status=1)
    [error] = report["diagnostics"]
    check(error["code"] == "FAI3001" and error["primary"]["file"] == file.name,
          "a provisional callback type hid a diagnostic")
    original = clients.pair("callback-provisional", project, "query", "type", "Bad.use")
    check(original["type"]["display"] == "(() -> () / 'e) -> () / 'e",
          "lost the forwarded effect on a rejected application")
    write(file, header + "tick\n")
    repaired = clients.pair("callback-repaired", project, "query", "type", "Bad.use")
    check(repaired["type"]["display"] == "(() -> () / { Clock | 'e }) -> () / { Clock | 'e }",
          "the repaired application retained a provisional type")
    write(file, broken)
    reverted = clients.pair("callback-reverted", project, "query", "type", "Bad.use")
    equal("reverted callback type", original, reverted)


def caller_edits(clients, project):
    """Track an inferred type across two callers, a second error and a repair."""
    file = project / "Bad.fai"
    prefix = "module Bad\n// λ\nlet choose b = if b then "
    callers = "\nlet apply b = choose b\nlet through b = apply b\n"
    broken = prefix + "42 else false" + callers

    def check_errors(label, text, fragments):
        write(file, text)
        report = clients.pair(label, project, "check", "--no-examples", status=1)
        spans = [(d["code"], d["primary"]["file"], d["primary"]["byteStart"], d["primary"]["byteEnd"])
                 for d in report["diagnostics"]]
        expected = [("FAI3001", file.name, text.encode().index(term), text.encode().index(term) + len(term))
                    for term in fragments]
        check(spans == expected, f"{label}: incorrect errors in dependent definitions: {spans}")

    def caller_type(label, expected):
        response = clients.pair(label, project, "query", "type", "Bad.through")
        check(response["target"]["path"] == "Bad.through" and response["type"]["display"] == expected,
              f"{label}: wrong inferred type for caller")
        return response

    check_errors("caller-diagnostic", broken, [b"false"])
    initial = caller_type("caller-provisional", "Bool -> Int")
    check_errors("caller-conflict", broken + "let wrong = through 0\n", [b"false", b"through 0"])
    write(file, broken + "public unfinished x = through x\n")
    caller_type("caller-incomplete", "Bool -> Int")
    write(file, prefix + '"yes" else "no"' + callers)
    caller_type("caller-repaired", "Bool -> String")
    write(file, broken)
    equal("reverted caller type", initial, caller_type("caller-reverted", "Bool -> Int"))


PREVIEWS = (
    ("value", "let z = (", {"z": "'a"}),
    ("application", "let z = (\nlet fresh w = w+2", {"z": "Bool"}),
    ("repair", "let z = (1)\nlet fresh w = w+2", {"z": "Int", "fresh": "Int -> Int"}),
    ("revert", "let z = (\nlet fresh w = w+2", {"z": "Bool"}),
    ("declared", "public z : Bool -> Int\nlet z = (", {"z": "Bool -> Int"}),
    ("tuple", "let z x = (x,", {"z": "'a -> 'a * {error}"}),
    ("lambda", "let z = fun x ->", {"z": "'a -> {error}"}),
    ("selection", "let z x = x.", {"z": "{  : 'a | _ } -> 'a"}),
    ("overflow", "let z = 18446744073709551616", {"z": "Int"}),
    ("pattern", "let z n = match n with | 18446744073709551616 -> true | _ -> false", {"z": "Int -> Bool"}),
)


def preview_edits(clients, project):
    """Exercise document-only types while editing the same source, including a repair and revert."""
    source = project / "Preview.fai"
    replies = {}
    for label, body, expected in PREVIEWS:
        write(source, "module Preview\n// λ\nlet positive y = y + 1\n" + body + "\n")
        result = clients.pair("preview-" + label, project, "query", "symbols")
        symbols = result["symbols"]
        actual = {item["name"]: item["signature"] for item in symbols}
        check(not result["truncated"] and len(actual) == len(symbols)
              and actual == {"positive": "Int -> Int", **expected},
              f"missing or stale provisional symbol after {label}: {actual}")
        replies[label] = result
    equal("restored editor ranges", replies["application"], replies["revert"])


def transfer_program(tool, clients, project, source, arguments, expected):
    """Build with one compiler, then run its own executable before the next compiler writes it."""
    image = project / ("transfer" + SUFFIX)
    image.unlink(missing_ok=True)
    built = clients.invoke(tool, project, ["build", source, "--out", image], direct=True)
    check(built["ok"] and image.is_file() and Path(built["artifact"]).samefile(image),
          "missing transfer executable")
    results = {}
    for workers in (1, 2):
        env = {**clients.env, "FAI_WORKERS": str(workers)}
        jit = clients.invoke(tool, project, ["run", source, "--", *arguments], direct=True,
                             structured=False, env=env)
        aot = process([image, *arguments], project, env, timeout=60)
        check(jit == expected and aot.stdout == expected.encode() and not aot.stderr,
              f"incorrect transfer with {workers} workers: {jit!r}, {aot.stdout[:240]!r}, {aot.stderr[:240]!r}")
        results[str(workers)] = {"jit": jit, "aot": aot.stdout.decode()}
    return results


def runtime_transfers(clients, project):
    """Check callback, channel and structural key behavior under both scheduler configurations."""
    fixture = compiler.ROOT / "bootstrap/fixtures/compatibility/RuntimeTransfer.fai"
    write(project / fixture.name, rebuild.regular(fixture).read_text(encoding="utf-8"))
    checked = clients.pair("transfer-check", project, "check", "--no-examples", direct=True)
    check(checked["ok"] and not checked["diagnostics"], "invalid runtime transfer source")
    result = clients.pair("transfer-forward", project, "query", "type", "RuntimeTransfer.forward", direct=True)
    check(result["target"]["path"] == "RuntimeTransfer.forward"
          and result["type"]["display"] == "('a -> 'b / 'e) -> 'a -> 'b / 'e", "wrong forwarded callback row")
    expected = "calls:suspension:buffers:fields:keys:tables\n"
    clients.record("transfer-execution", [
        transfer_program(tool, clients, project, fixture.name, ["λ", "runtime"], expected) for tool in clients.tools
    ])


def numeric_expected():
    """The source values determine these answers independently of the reference compiler."""
    fixture = compiler.ROOT / "bootstrap/fixtures/compatibility/HigherOrderNumbers.fai"
    return {"source": compiler.file_digest(rebuild.regular(fixture)),
            "arguments": ["unary", "partial", "binary", "unknown"],
            "results": {str(n): {"jit": "ok:ok:ok:wrong\n", "aot": "ok:ok:ok:wrong\n"} for n in (1, 2)}}


def numeric_callbacks(clients, project):
    """Do not take the result of an indirect full-width integer call from the Rust release."""
    fixture = compiler.ROOT / "bootstrap/fixtures/compatibility/HigherOrderNumbers.fai"
    expected = numeric_expected()
    write(project / fixture.name, rebuild.regular(fixture).read_text(encoding="utf-8"))
    observed = {"source": compiler.file_digest(project / fixture.name), "arguments": expected["arguments"]}
    observed["results"] = transfer_program(clients.tools[1], clients, project, fixture.name,
                                           observed["arguments"], expected["results"]["1"]["jit"])
    equal("higher-order integer results", expected, observed)
    rebuild.write(clients.output / "numeric-callbacks.json", observed)


def commands(clients, project):
    source = project / "Arithmetic.fai"
    write(source, ARITHMETIC)
    write(project / "Client.fai", CLIENT)
    clients.pair("check-cold", project, "check", "--no-examples", direct=True)
    clients.pair("check", project, "check")
    pids = clients.status(project)
    for query in QUERIES:
        answer = clients.pair("query-" + query[0], project, "query", *query)
        if query[0] == "docs":
            check(answer["doc"]["markdown"] == "Increment λ." and len(answer["contracts"]) == 2,
                  "documentation or attached examples missing")
        if query[0] == "refs":
            check(len(answer["references"]) == 4, "missing use sites")
        if query[0] == "search":
            check(any(hit["symbol"]["path"] == "Client.combine" and hit["score"] == 1.0
                      for hit in answer["results"]), "missing exact type match")
    clients.pair("query-absent", project, "query", "def", "Arithmetic.missing", status=1)
    check(not clients.pair("outline-standard", project, "query", "outline", "List")["outline"],
          "outline selected a standard module")
    check(clients.pair("outline-path", project, "query", "outline", "Arithmetic.fai")["outline"],
          "outline missed a selected file")
    check(not clients.pair("api-path", project, "query", "api", "Arithmetic.fai")["exports"],
          "API module selector accepted a filename")
    clients.pair("type-module-position", project, "query", "type", "Client:3:8", status=1)
    nested = clients.pair("nested-without-root", project, "query", "def", "Nested.sum")
    check(nested["target"]["path"] == "Arithmetic.Nested.sum", "wrong unique nested binding")
    check(not clients.pair("malformed-search", project, "query", "search", "Int ->")["results"],
          "invalid search matched declarations")
    reference = clients.pair("standard-docs", project, "query", "docs", "List.map")
    check([row["kind"] for row in reference["contracts"]] == ["example", "forall"],
          "standard documentation lost contracts")
    clients.pair("standard-signature", project, "query", "type", "List.foldl")
    write(source, ARITHMETIC.replace("Increment λ.", "New description 🙂."))
    clients.pair("query-moved", project, "query", "docs", "Arithmetic.inc")
    write(source, ARITHMETIC)
    broken = project / "Bad.fai"
    write(broken, "module Bad\n// λ\nlet problem = Absent.value\n")
    diagnostic = clients.pair("diagnostic", project, "check", "--no-examples", status=1)
    [problem] = diagnostic["diagnostics"]
    check(problem["code"] == "FAI2008" and problem["primary"]["file"] == "Bad.fai",
          "expected located unknown module")
    for key, (source, codes) in ERRORS.items():
        write(broken, f"module Bad\n// λ\n{source}\n")
        response = clients.pair("error-" + key, project, "check", "--no-examples", status=1)
        check([d["code"] for d in response["diagnostics"]] == codes, f"unexpected {key} diagnostics")
    peer = project / "Peer.fai"
    for key, (first, second, codes) in RELATED_ERRORS.items():
        write(broken, first + "\n")
        write(peer, "// λ\n" + second + "\n")
        response = clients.pair("related-error-" + key, project, "check", "--no-examples", status=1)
        check([d["code"] for d in response["diagnostics"]] == codes,
              f"unexpected cross-file {key} diagnostics")
    peer.unlink()
    callback_edits(clients, project)
    caller_edits(clients, project)
    broken.unlink()
    clients.pair("check-repaired", project, "check", "--no-examples")
    check(clients.status(project) == pids, "daemon restarted after an invalid edit")
    messy = project / "Messy.fai"
    unformatted = "module Messy\nlet  number   =   1+2\n"
    write(messy, unformatted)
    clients.pair("format-check", project, "fmt", "--check", "Messy.fai", status=1)
    formats = []
    for tool in clients.tools:
        write(messy, unformatted)
        clients.invoke(tool, project, ["fmt", "Messy.fai"])
        formats.append(messy.read_text(encoding="utf-8"))
    clients.record("format", formats)
    check(formats[0] != unformatted, "formatter failed to change the source")
    clients.pair("format-idempotent", project, "fmt", "--check", "Messy.fai")
    write(project / "Main.fai", ENTRY)
    argv = ["space here", "", "λ"]
    for direct in (False, True):
        out = clients.pair(f"jit-{'cold' if direct else 'daemon'}", project, "run", "Main.fai",
                           "--", *argv, direct=direct, structured=False)
        check(out == "42:space here::λ\n", "application arguments changed")
    executable = project / ("program" + SUFFIX)
    clients.pair("build", project, "build", "Main.fai", "--out", executable)
    check(process([executable, *argv], project, clients.env).stdout == "42:space here::λ\n".encode(),
          "unexpected AOT output")
    saved = compiler.file_digest(executable)
    write(project / "Main.fai", "module Main\npublic main : Runtime -> Unit\nlet main rt = missing\n")
    clients.pair("build-error", project, "build", "Main.fai", "--out", executable, status=1)
    check(compiler.file_digest(executable) == saved, "failed build overwrote a prior executable")
    for mode, flags in (("daemon", []), ("cold", ["--no-daemon"])):
        results = []
        for tool in clients.tools:
            args = [tool, "--no-local", "--offline", "--color=never", "-C", project, *flags, "run", "Main.fai"]
            response = process(args, project, clients.env, status=4)
            check(not response.stdout and b"FAI2001" in response.stderr, "compile failure escaped to stdout")
            results.append(response.stderr.decode())
        clients.record("run-error-" + mode, results)
    write(project / "Main.fai", 'module Main\npublic main : Runtime -> Unit / { Console }\n'
          'let main rt =\n  let line = rt.console.readLine ()\n'
          '  let eof = rt.console.readLine ()\n  let _ = rt.console.writeError "diagnostic"\n'
          '  match (line, eof) with\n  | (Ok (Some value), Ok None) -> rt.console.writeLine value\n'
          '  | _ -> ()\n')
    payload = "π and 🙂\r\n".encode()
    for mode, flags in (("daemon", []), ("cold", ["--no-daemon"])):
        results = []
        for tool in clients.tools:
            args = [tool, "--no-local", "--offline", "-C", project, *flags, "run", "Main.fai"]
            response = process(args, project, clients.env, stdin=payload)
            check(response.stdout == "π and 🙂\n".encode() and response.stderr == b"diagnostic\n",
                  f"{mode}: unexpected stdio {response.stdout[:200]!r}, {response.stderr[:200]!r}")
            results.append([response.stdout.decode(), response.stderr.decode()])
        clients.record("stdio-" + mode, results)


def entry_points(clients, project):
    """Check the runtime-to-main application, including secondary source locations."""
    source = project / "Main.fai"
    executable = project / ("entry" + SUFFIX)
    for label, (body, code) in ENTRY_ERRORS.items():
        write(source, "module Main\n// λ\n" + body + "\n")
        result = clients.pair("entry-error-" + label, project, "build", "Main.fai", "--out",
                              executable, status=1)
        [error] = result["diagnostics"]
        check(error["code"] == code and not executable.exists(), f"{label}: invalid startup succeeded")
        if label in {"custom", "default"}:
            [related] = error["secondary"]
            path = "Main.fai" if label == "custom" else "<std>/core/Prelude.fai"
            check(related["span"]["file"] == path and related["label"] == "runtime value selected here",
                  f"{label}: wrong runtime location")
    write(source, ENTRY_ALIAS)
    answer = clients.pair("entry-alias-jit", project, "run", "Main.fai", structured=False)
    check(answer == "entry\n", "function-valued main did not execute exactly once")
    clients.pair("entry-alias-aot", project, "build", "Main.fai", "--out", executable)
    check(process([executable], project, clients.env).stdout == b"entry\n",
          "native main did not receive the runtime and its row offset")


def reachability(clients, project):
    """A dormant helper can name a valid member of a file with an unrelated error."""
    write(project / "Other.fai", "module Other\npublic add : Int -> Int\n"
          "let add x = x + 1\nlet bad = missing\n")
    main = project / "Main.fai"
    initial = ('module Main\nlet hidden x = Other.add x\n'
               'public main : Runtime -> Unit / { Console }\n'
               'let main r = r.console.writeLine (Int.toString 42)\n')
    write(main, initial)
    diagnostic = clients.pair("unrelated-check", project, "check", "--no-examples", status=1)
    [error] = diagnostic["diagnostics"]
    check(error["code"] == "FAI2001" and error["primary"]["file"] == "Other.fai",
          "the workspace check did not find the unrelated file's error")
    executable = project / ("selected" + SUFFIX)
    args = ("build", "Main.fai", "--out", executable)
    answer = clients.pair("unrelated-jit", project, "run", "Main.fai", structured=False)
    check(answer == "42\n", "unrelated error blocked the selected program")
    clients.pair("unrelated-aot", project, *args)
    check(process([executable], project, clients.env).stdout == b"42\n", "unexpected native answer")
    saved = compiler.file_digest(executable)
    write(main, initial.replace("Int.toString 42", "Int.toString (Other.add 41)"))
    failed = clients.pair("reached-error", project, *args, status=1)
    check(failed["diagnostics"] == [error] and compiler.file_digest(executable) == saved,
          "reached file diagnostics differ or replaced the last successful executable")
    write(main, initial)
    answer = clients.pair("unrelated-again", project, "run", "Main.fai", structured=False)
    check(answer == "42\n", "removed dependency still blocked execution")


def test_reports(clients, project):
    write(project / "Arithmetic.fai", ARITHMETIC)
    cases = project / "Cases.fai"
    write(cases, CASES)
    options = ["test", "--seed", "42", "--count", "24", "--max-size", "16"]
    listed = clients.pair("test-list", project, *options, "--list")
    check(listed["total"] == 5 and listed["summary"]["listed"] == 5, "incomplete test discovery")
    test = clients.pair("test-pass", project, *options)
    check(test["passed"] == 4 and test["summary"]["skipped"] == 1, "wrong test counts")
    listings = []
    for tool in clients.tools:
        human = clients.invoke(tool, project, [*options, "--list", "--color=never"], structured=False)
        text, count = re.subn(r"finished in [0-9]+\.[0-9]{2}s(?=\n?$)", "finished in TIME", human)
        check(count == 1 and "λ: one" in text, "missing live selection or human test summary")
        listings.append(text)
    clients.record("test-human", listings)
    clients.pair("test-filter", project, *options, "--match", "λ: one", direct=True)
    changed = CASES.replace('Test.test "λ: one"', 'Test.focus (Test.test "λ: one"').replace(
        "inc 41)),", "inc 41))),")
    write(cases, changed)
    focus = clients.pair("test-focus", project, *options)
    check(focus["focused"] and focus["total"] == 1, "focused case not isolated")
    deny = clients.pair("test-deny", project, *options, "--deny-focused", status=1)
    check(deny["diagnostics"][0]["code"] == "FAI6008", "focus not rejected")
    write(cases, CASES.replace("Int.toString 42", "Int.toString 41"))
    reports = []
    results = []
    for tool in clients.tools:
        path = project / "test.xml"
        path.unlink(missing_ok=True)
        results.append(clients.invoke(tool, project, [*options, "--junit", path], status=1))
        reports.append(junit(path))
    clients.record("test-failure", results)
    clients.record("junit-failure", reports)
    check(results[1]["summary"]["failed"] == 1 and results[1]["diagnostics"][0]["code"] == "FAI6009",
          "expected one structured assertion failure")
    assertion = results[1]["diagnostics"][0]["primary"]
    check(cases.read_bytes()[assertion["byteStart"]:assertion["byteEnd"]] == b"Expect.equal",
          "assertion span must cover the reference")
    write(cases, 'module Cases\n// λ\nlet equal = Expect.equal\n'
          'tests : Test.Suite Test.Context { }\n'
          'let tests = Test.test "aliased" (fun _ -> equal Int.toString 41 42)\n')
    alias = clients.pair("test-aliased-assertion", project, *options, status=1)
    site = alias["diagnostics"][0]["primary"]
    check(cases.read_bytes()[site["byteStart"]:site["byteEnd"]] == b"Expect.equal",
          "first-class assertion lost its original range")
    discarded = ('module Cases\n// λ\nlet unused _ =\n  let _ = Expect.fail "unlinked"\n  Test.pass\n'
                 'let body _ =\n  let ignored = Expect.fail "lost"\n  let _ = Test.pass\n  Test.pass\n'
                 'tests : Test.Suite Test.Context { }\n'
                 'let tests = Test.describe "both" [Test.test "one" body, Test.test "two" body]\n')
    write(cases, discarded)
    checked = clients.pair("test-discarded-check", project, "check", "--no-examples")
    check(not checked["diagnostics"], "discarded checks should only be reported during lowering")
    for label, extra in (("test-discarded-list", ["--list"]), ("test-discarded", [])):
        observed = clients.pair(label, project, *options, *extra)
        diagnostics = observed["diagnostics"]
        ranges = [d["primary"] for d in diagnostics]
        check([(d["code"], d["severity"]) for d in diagnostics] == [("FAI6011", "warning")] * 2
              and [cases.read_bytes()[r["byteStart"]:r["byteEnd"]] for r in ranges] ==
              [b'Expect.fail "lost"', b'Test.pass'], "missing or duplicated discarded check")
    write(cases, discarded.replace('Expect.fail "lost"\n  let _ = Test.pass\n  Test.pass',
                                   "Test.pass\n  let later _ = ignored\n  later ()"))
    repaired = clients.pair("test-discarded-repaired", project, *options)
    check(not repaired["diagnostics"], "a captured check is still in use")
    write(cases, CASES)
    write(project / "Arithmetic.fai", ARITHMETIC.replace("inc 1 = 2", "inc 1 = 3"))
    clients.pair("example-failure", project, "check", status=1)
    clients.pair("skip-examples", project, "check", "--no-examples")
    write(project / "Arithmetic.fai", ARITHMETIC.replace("inc 1 = 2", "inc 1"))
    blocked = clients.pair("test-blocked", project, *options, status=1)
    check(blocked["summary"]["blocked"] == 2 and not blocked["events"],
          "invalid contract did not block execution")
    write(project / "Arithmetic.fai", ARITHMETIC.replace("inc 1 = 2", "1 / 0 = 1"))
    crash = clients.pair("test-crash", project, *options, status=1)
    check(crash["summary"]["crashed"] == 1 and crash["summary"]["passed"] == 3,
          "a crashing example prevented subsequent execution")
    write(project / "Arithmetic.fai", ARITHMETIC.replace("inc x = x + 1\n\nmodule", "inc x = x\n\nmodule"))
    failed = clients.pair("test-property", project, *options, status=1)
    [counterexample] = [event["counterexample"] for event in failed["events"] if "counterexample" in event]
    check(counterexample == "x = 0", "incorrect shrunk counterexample")
    write(project / "Arithmetic.fai", ARITHMETIC)
    write(project / "Streams.fai", "module Streams\n"
          "public values : Result (List Int) String\n"
          "let values = Stream.toList (Stream.singleton 42)\n"
          "example: values = Ok [42]\n"
          "example: Stream.toList (Stream.cons 1 (Stream.fromList [2, 3])) = Ok [1, 2, 3]\n"
          'example: Http.bodyText (Stream.fromList [Bytes.fromString "λ"]) = Ok "λ"\n')
    clients.pair("pure-stream-check", project, "check", "Streams.fai")
    streams = clients.pair("pure-stream-test", project, *options, "Streams.fai")
    check(streams["passed"] == streams["total"] == 3, "incomplete pure stream checks")


def generators(clients, project):
    """Switch the generator for one opaque header type in a warm test session."""
    path = project / "Cases.fai"
    options = ["test", "--seed", "42", "--count", "24", "--max-size", "16"]
    ordinary = ("module Cases\nforall h: Headers.fromList (Headers.toList h) = h\n"
                "forall hs: List.map (fun h -> Headers.fromList (Headers.toList h)) hs = hs\n")
    write(path, ordinary)
    original = clients.pair("headers-generated", project, *options)
    check(original["total"] == original["passed"] == 2, "incomplete header generators")
    write(path, "module Cases\nforall h: Headers.toList h = []\nexample: true\n")
    failure = clients.pair("headers-shrink", project, *options, status=1)
    first, second = failure["events"]
    check(first["status"] == "failed" and first["counterexample"] == 'h = [("", "")]'
          and second["status"] == "passed", "header fields did not generate, shrink or render")
    custom = ('module Cases\nchosen : Test.Arbitrary Headers\n'
              'let chosen = { gen = fun size seed -> (Headers.fromList [("X", "chosen")], seed), '
              'show = fun h -> "chosen", shrink = fun h -> [] }\n')
    law = 'forall h: Headers.get "X" h = Some "chosen"\n'
    write(path, custom + law)
    selected = clients.pair("headers-custom", project, *options)
    check(selected["total"] == selected["passed"] == 1, "missing custom header generator")
    write(path, custom + "let other = chosen\n" + law)
    ambiguous = clients.pair("headers-ambiguous", project, *options, status=1)
    check(ambiguous["notRun"] == 1 and ambiguous["diagnostics"][0]["code"] == "FAI6006",
          "multiple header overrides did not prevent generation")
    write(path, ordinary)
    equal("default header generator after removal", original, clients.pair("headers-restored", project, *options))
    write(path, "module Cases\nlet attempt = TextPairs.arbitrary\n")
    hidden = clients.pair("headers-internal", project, "check", "--no-examples", status=1)
    check([d["code"] for d in hidden["diagnostics"]] == ["FAI2020"], "the SDK generator escaped its scope")
    write(path, "module Cases\ntype Ring = | Loop Ring\nlet visit (Loop r) = true\nforall r: visit r\n")
    recursive = clients.pair("test-nonfinite", project, *options, status=1)
    check(recursive["notRun"] == 1 and recursive["diagnostics"][0]["code"] == "FAI6005",
          "an uninhabited recursive binder reached generation")
    write(path, "module Cases\nexample: const true (fun r -> r.value)\n")
    unsupported = clients.pair("test-unsupported", project, *options, status=1)
    check(unsupported["notRun"] == 1 and unsupported["diagnostics"][0]["code"] == "FAI6002",
          "a missing field offset reached execution")
    write(path, "module Cases\nforall x: (match Some x with | Some n -> n = x)\n")
    incomplete = clients.pair("test-missing-arm", project, *options, status=1)
    check(incomplete["summary"]["blocked"] == 1 and not incomplete["events"]
          and incomplete["diagnostics"][0]["help"] == "add arms for: None", "missing constructor hint")


def deadlines(clients, project):
    """Keep discovery, cooperative case cancellation and cleanup independently bounded."""
    path = project / "Cases.fai"
    write(path, SLOW_DISCOVERY)
    discovery = {**clients.env, "FAI_TEST_DISCOVERY_TIMEOUT_MS": "1000", "FAI_TEST_TIMEOUT_MS": "180000"}
    blocked = clients.pair("test-discovery-timeout", project, "test", "--list", "--seed", "42",
                           direct=True, env=discovery, status=1, timeout=120)
    check(not blocked["events"] and [d["code"] for d in blocked["diagnostics"]] == ["FAI6008"]
          and "TimedOut" in blocked["diagnostics"][0]["message"], "unbounded test discovery")
    write(path, SLOW_CASE)
    execution = {**clients.env, "FAI_TEST_DISCOVERY_TIMEOUT_MS": "120000",
                 "FAI_TEST_TIMEOUT_MS": "1000", "FAI_TEST_CLEANUP_TIMEOUT_MS": "5000"}
    result = clients.pair("test-cancellation", project, "test", "--seed", "42",
                          direct=True, env=execution, status=1)
    check([row["status"] for row in result["events"]] == ["timedOut", "errored", "passed"],
          "timeout was lost, fabricated from an application message, or stopped the next test")
    case = result["events"][0]
    check(case.get("output") == "RELEASED\n" and len(case["failures"]) == 2
          and "cleanup failed" in case["failures"][0]["message"], "lost fixture cleanup at timeout")


def active_edit(clients, project):
    """A test reading an earlier snapshot cannot block a check or borrow its spans."""
    source = project / "Active.fai"
    reports = []
    write(source, "module Active\nlet ready = 1\n")
    for tool in clients.tools:
        clients.invoke(tool, project, ["check", "--no-examples"])
    pids = clients.status(project)
    for tool in clients.tools:
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            listener.settimeout(90)
            write(source, ACTIVE.replace("PORT", str(listener.getsockname()[1])))
            args = [tool, "--offline", "--no-local", "-C", project, "test", "--seed", "42", "--color=never"]
            child = subprocess.Popen(args, cwd=project, env=clients.env, stdin=subprocess.DEVNULL,
                                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            progress = threading.Event()
            lines = []

            def collect():
                try:
                    for line in child.stdout:
                        lines.append(line)
                        if b"example" in line and line.rstrip().endswith(b"... ok"):
                            progress.set()
                finally:
                    progress.set()

            reader = threading.Thread(target=collect, daemon=True)
            reader.start()
            try:
                check(progress.wait(120) and reader.is_alive(),
                      f"no live test progress: {b''.join(lines)[:800]!r}")
                peer, _ = listener.accept()
                with peer:
                    write(source, "module Active\nlet value = missing\n")
                    edit = clients.invoke(tool, project, ["check", "--no-examples"], status=1, timeout=60)
                    check([d["code"] for d in edit["diagnostics"]] == ["FAI2001"], "stale concurrent check")
                    check(pids == clients.status(project), "another daemon took over the in-flight test")
                    peer.sendall(b"x")
                check(child.wait(timeout=120) == 1, "old test failure was lost")
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=30)
                reader.join(timeout=10)
                child.stdout.close()
            check(not reader.is_alive(), "test stream did not close")
            output = b"".join(lines).decode().replace("\r\n", "\n")
            check("running::receive [test, Active.fai:7:3] ... ok" in output
                  and "running::old failure [test, Active.fai:8:3]" in output
                  and "FAI6009" in output and "FAI2001" not in output,
                  f"test report lost earlier coordinates: {output[:900]}")
            normalized, count = re.subn(r"finished in [0-9]+\.[0-9]{2}s(?=\n?$)", "finished in TIME", output)
            check(count == 1, "missing live test summary")
            reports.append({"edit": edit, "test": normalized})
    clients.record("test-active-edit", reports)
    write(source, "module Active\nlet repaired = 42\n")
    clients.pair("test-active-repair", project, "query", "type", "Active.repaired")
    check(pids == clients.status(project), "daemon did not survive concurrent validation")


def package(root, name, extra=""):
    write(root / "fai.toml", f'manifest-version = 1\n[package]\nname = "{name}"\n'
          'version = "0.1.0"\npublish = false\n' + extra)


def packages(clients, base):
    package(base / "core", "values")
    write(base / "core/src/Values.fai", "module Values\npublic value : Int\nlet value = 40\n"
          "public type Runtime = { increment : Int }\n"
          "public add : Runtime -> Int\nlet add r = value + r.increment\n"
          "internal opaque type Hidden = | Seal Int\n"
          "internal privateValue : Int\nlet privateValue = 7\n")
    package(base / "facade", "facade", '[dependencies]\nvalues = { path = "../core" }\n')
    write(base / "facade/src/Facade.fai", "module Facade\npublic import values.Values as Numbers\n")
    project = base / "app"
    package(project, "app", '[dependencies]\nservice = { path = "../facade" }\n'
            '[dev-dependencies]\nfixture = { path = "../core" }\n')
    write(project / "src/Answer.fai", "module Answer\nimport service.Facade as F\n"
          "config : F.Numbers.Runtime\nlet config = { increment = 2 }\n"
          "public answer : Int\nlet answer = F.Numbers.add config\n")
    write(project / "src/Main.fai", "module Main\npublic main : Runtime -> Unit / { Console }\n"
          "let main rt = rt.console.writeLine (Int.toString Answer.answer)\n")
    write(project / "tests/Answers.fai", 'module Answers\nimport fixture.Values as Data\n'
          'tests : Test.Suite Test.Context { }\nlet tests = Test.test "development" (fun _ ->\n'
          '  Expect.equal Int.toString Answer.answer (Data.value + 2))\n')
    lock = project / "fai.lock"
    locks = []
    for tool in clients.tools:
        lock.unlink(missing_ok=True)
        clients.invoke(tool, project, ["resolve"], direct=True, structured=False)
        locks.append(compiler.file_digest(lock))
    clients.record("resolve", locks)
    clients.pair("package-check", project, "check", "--no-examples", frozen=True)
    clients.pair("package-identity", project, "query", "type", "Answer.answer", frozen=True)
    clients.pair("package-tests", project, "test", "--seed", "42", frozen=True)
    result = clients.pair("package-run", project, "run", frozen=True, structured=False)
    check(result == "42\n", "re-exported dependency resolved incorrectly")
    out = project / ("linked" + SUFFIX)
    clients.pair("package-build", project, "build", "--bin", "app", "--out", out, frozen=True)
    check(process([out], project, clients.env).stdout == b"42\n", "package executable failed")
    dormant = project / "src/Dormant.fai"
    definition = ("module Dormant\nlet compare x y = x - y\n"
                  "public show : Int -> String\nlet show n = Int.toString ")
    write(dormant, definition + "n\n")
    warnings = clients.pair("package-all-warnings", project, "check", "--no-examples", frozen=True)
    [warning] = warnings["diagnostics"]
    check(warning["code"] == "FAI2010" and warning["severity"] == "warning",
          "missing prelude shadow warning from the checked library")
    main = project / "src/Main.fai"
    original = main.read_bytes()
    # A direct call through a primitive forwarder drops the source-level
    # helper. A computed operand or an escaping function keeps its file live.
    escaped = "(if Answer.answer = 42 then Dormant.show else Int.toString)"
    for action, call, operand, expected, answer in (
        ("unlinked", "Int.toString", "n", [], b"42\n"),
        ("forwarded", "Dormant.show", "n", [], b"42\n"),
        ("linked", "Dormant.show", "(n + 1)", [warning], b"43\n"),
        ("restored", "Dormant.show", "n", [], b"42\n"),
        ("escaped", escaped, "n", [warning], b"42\n"),
        ("removed", "Int.toString", "n", [], b"42\n"),
    ):
        write(dormant, definition + operand + "\n")
        write(main, original.decode().replace("Int.toString", call))
        builds = []
        for tool in clients.tools:
            out.unlink(missing_ok=True)
            result = clients.invoke(tool, project, ["build", "src/Main.fai", "--out", out], frozen=True)
            check(process([out], project, clients.env).stdout == answer, f"incorrect {action} output")
            builds.append(result)
        clients.record("package-warning-" + action, builds)
        check(all(result["diagnostics"] == expected for result in builds),
              f"incorrect {action} executable warnings")
    dormant.unlink()
    invalid = project / "src/Bad.fai"
    for label, (body, code) in PACKAGE_ERRORS.items():
        write(invalid, "module Bad\n// λ\n" + body + "\n")
        response = clients.pair("package-error-" + label, project, "check", "--no-examples",
                                status=1, frozen=True)
        check([item["code"] for item in response["diagnostics"]] == [code],
              f"wrong import diagnostic for {label}")
    invalid.unlink()
    check(compiler.file_digest(lock) == locks[0], "a frozen operation modified the lock")
    original = lock.read_bytes()
    lock.write_bytes(b"not valid metadata\n")
    try:
        clients.pair("invalid-lock", project, "check", "--no-examples", status=3, direct=True, frozen=True)
        check(lock.read_bytes() == b"not valid metadata\n", "invalid lock was overwritten")
    finally:
        lock.write_bytes(original)
    clients.pair("lock-repaired", project, "check", "--no-examples", frozen=True)


def check_graphs(path, target, members):
    graphs = tomllib.loads(path.read_text(encoding="utf-8"))["graphs"]
    check(len(graphs) == len(members) and {(g["root"], g["target"]) for g in graphs} ==
          {(member, target) for member in members}, "incomplete native package lock")


def catalog_inputs():
    selected = subprocess.check_output(["git", "ls-files", "-z", "--", "packages/*.fai",
                                        "packages/*fai.toml"], cwd=compiler.ROOT).decode().split("\0")
    return {name: compiler.file_digest(rebuild.regular(compiler.ROOT / name)) for name in selected if name}


def catalog_effects(clients, project):
    """Both helpers pass their tests with pure streams. Check their inferred use-site types too."""
    fold = clients.pair("catalog-fold-effects", project, "query", "type", "CompressionStreamSpec.collect",
                        "--package", "compression", direct=True, frozen=True)
    display = fold["type"]["display"]
    check(fold["target"]["path"] == "CompressionStreamSpec.collect"
          and display.startswith("Reader 'a 'e -> ") and display.endswith(" / 'e"),
          "a pure fold callback closed the reader's effect")
    producer = clients.pair("catalog-producer-effects", project, "query", "type", "GzipSpec.producer",
                            "--package", "web", direct=True, frozen=True)
    check(producer["target"]["path"] == "GzipSpec.producer" and producer["type"]["display"] == "'a -> Check",
          "constructing a response incurred its deferred writer's effects")


def package_catalog(clients, base):
    """Create one offline native graph per real workspace member, then freeze it."""
    members, libraries = catalog()
    inputs = catalog_inputs()
    for name in inputs:
        destination = base / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(compiler.ROOT / name, destination)
    project = base / "packages"
    lock = project / "fai.lock"
    target = compiler.host()[0]
    locks = []
    for tool in clients.tools:
        lock.unlink(missing_ok=True)
        clients.invoke(tool, project, ["resolve", "--target", target], direct=True, structured=False)
        check_graphs(lock, target, members)
        locks.append(compiler.file_digest(lock))
    clients.record("catalog-resolve", locks)
    def compare(label, name, *selection):
        try:
            result = clients.pair(label, project, "check", "--no-examples", "--package", name, *selection,
                                  direct=True, frozen=True)
            check(result["ok"] is True, f"{label} did not check")
        except (OSError, KeyError, ValueError, subprocess.SubprocessError) as error:
            clients.failed(label, error)

    for name, source in sorted(libraries.items()):
        compare("catalog-" + name, name, source)
    for name in sorted(projects()):
        compare("catalog-member-" + name, name)
    catalog_effects(clients, project)
    check(compiler.file_digest(lock) == locks[0], "frozen library checks modified the workspace lock")
    check(inputs == {name: compiler.file_digest(rebuild.regular(base / name)) for name in inputs},
          "a frozen library check changed its inputs")
    rebuild.write(clients.output / "catalog-inputs.json", inputs)
    shutil.copyfile(lock, clients.output / "catalog.lock")


def native_inputs(clients, project):
    package(project, "native-app", '[native]\nlibrary-dirs = ["native code"]\nlibraries = ["answer"]\n')
    write(project / "src/Main.fai", 'module Main\nforeign "native_answer" increment : Int -> Int / { Console }\n'
          'public main : Runtime -> Unit / { Console }\n'
          'let main rt = rt.console.writeLine (Int.toString (increment 41))\n')
    native = project / "native code"
    write(native / "answer.c", "#include <stdint.h>\n#ifdef _WIN32\n__declspec(dllexport)\n#endif\n"
          "int64_t native_answer(int64_t n) { return n + 1; }\n")
    if os.name == "nt":
        command = ["cl.exe", "/nologo", "/LD", "answer.c", "/link", "/OUT:answer.dll"]
        search = "PATH"
    else:
        apple = sys.platform == "darwin"
        command = [os.environ.get("CC", "cc"), "-dynamiclib" if apple else "-shared", "-fPIC",
                   "answer.c", "-o", "libanswer.dylib" if apple else "libanswer.so"]
        search = "DYLD_LIBRARY_PATH" if apple else "LD_LIBRARY_PATH"
    process(command, native, clients.env)
    clients.invoke(clients.tools[0], project, ["resolve"], direct=True, structured=False)
    result = clients.pair("native-run", project, "run", frozen=True, structured=False)
    check(result == "42\n", "unexpected result from shared library")
    out = project / ("caller" + SUFFIX)
    clients.pair("native-build", project, "build", "--bin", "native-app", "--out", out, frozen=True)
    env = dict(clients.env)
    env[search] = str(native) + os.pathsep + env.get(search, "")
    check(process([out], project, env).stdout == b"42\n", "native executable failed")


def libraries(clients, base):
    for name in ("encoding", "semver"):
        source = PACKAGE_ROOT / name
        for directory in ("src", "examples"):
            shutil.copytree(source / directory, base / name / directory)
        shutil.copyfile(source / "fai.toml", base / name / "fai.toml")
    project = base / "consumer"
    package(project, "consumer", '[dependencies]\nencoding = { path = "../encoding" }\n'
            'semver = { path = "../semver" }\n')
    write(project / "src/Main.fai", LIBRARIES)
    clients.invoke(clients.tools[0], project, ["resolve"], direct=True, structured=False)
    clients.pair("libraries-check", project, "check", "--no-examples", frozen=True)
    expected = "1.2.3-rc.1+build:λ:yes:29/02/2024:RmFpIQ==\n"
    answer = clients.pair("libraries-jit", project, "run", frozen=True, structured=False)
    check(answer == expected, "unexpected library JIT result")
    executable = project / ("libraries" + SUFFIX)
    clients.pair("libraries-aot", project, "build", "--bin", "consumer", "--out", executable, frozen=True)
    check(process([executable], project, clients.env).stdout == expected.encode(), "library AOT result differs")


def copy_compiler(project):
    source = compiler.ROOT / "compiler"
    project.mkdir()
    for item in ("fai.toml", "fai.lock"):
        shutil.copyfile(rebuild.regular(source / item), project / item)
    for group in ("src", "bench", "tests"):
        for file in sorted((source / group).rglob("*.fai")):
            dest = project / file.relative_to(source)
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(rebuild.regular(file), dest)


def compiler_project(clients, project):
    """Cross the public package and test interfaces using the compiler itself."""
    copy_compiler(project)
    original = rebuild.inventory(project)
    clients.pair("compiler-project", project, "check", "--no-examples", frozen=True)
    tests = clients.pair("compiler-tests", project, "check", "--no-examples", "tests", frozen=True)
    check(tests["ok"], "the compiler's own test sources did not check as a package")
    selected = clients.pair("compiler-query", project, "query", "type", "TypeDisplay.show", frozen=True)
    check(selected["target"]["name"] == "show" and selected["type"]["display"] == "Ty -> String",
          "wrong compiler signature")
    symbols = clients.pair("compiler-symbols", project, "query", "symbols", frozen=True)
    signatures = {item["path"]: item["signature"] for item in symbols["symbols"]}
    check(not symbols["truncated"] and len(signatures) == len(symbols["symbols"])
          and signatures["ProgramEntry.concrete"] == "{ base : 'a, inherited : Option 'b | _ } -> List 'a",
          "incomplete compiler index or inconsistent record variable numbering")
    test = clients.pair("compiler-edit-test", project, "test", "--seed", "42", "--match",
                         "refresh byte coordinates", "--deny-focused", "tests/DocumentIndexTests.fai",
                         frozen=True)
    check(test["total"] == test["passed"] == 1 and test["events"][0]["kind"] == "test",
          "expected the compiler document edit test")
    check(original == rebuild.inventory(project), "checking the compiler changed a frozen input")


def compiler_build(clients, project):
    """The installed compiler must also rebuild itself through its own package graph."""
    copy_compiler(project)
    original = rebuild.inventory(project)
    kit = clients.tools[1].parent.parent / "sdk"
    files = [project / "src" / name.removeprefix("/src/")
             for name in rebuild.source_args(rebuild.inventory(project / "src"))]
    products, checks, builds = [], [], []
    out = project.parent / ("self compiler" + SUFFIX)
    for client in clients.tools:
        out.unlink(missing_ok=True)
        builds.append(clients.invoke(client, project, ["build", "--bin", "fai-boot", "--out", out],
                                     direct=True, frozen=True, timeout=900))
        products.append(compiler.file_digest(rebuild.regular(out)))
        result = process([out, "program", "check", kit, *files], project, clients.env, timeout=900)
        row = json.loads(result.stdout)
        check(not result.stderr and row.get("schemaVersion") == 1 and row.get("ok") and
              not row["diagnostics"] and row["signatures"].keys() == row["locals"].keys() and
              {"Main.main", "Main.runtime", "FunctionalInfer.group"} <= row["signatures"].keys(),
              f"incomplete compiler package self-check: {str(row)[:500]}")
        checks.append({key: row[key] for key in ("signatures", "locals", "work")})
        check(rebuild.inventory(project) == original, "compiler package build changed frozen inputs")
    rebuild.write(clients.output / "package-products.json", dict(zip(("rust", "fai"), products, strict=True)))
    clients.record("compiler-package-build", builds)
    clients.record("compiler-package-self-check", checks)


def query_benchmark(clients, project):
    """The compiler's second executable starts its own allocation window around the edits."""
    copy_compiler(project)
    inputs = rebuild.inventory(project)
    out = project.parent / ("query work" + SUFFIX)
    observations = {}
    for name, tool in zip(("rust", "fai"), clients.tools, strict=True):
        out.unlink(missing_ok=True)
        build = clients.invoke(tool, project, ["build", "--bin", "query-work", "--out", out],
                               direct=True, frozen=True, timeout=900)
        check(build["ok"] and not build["diagnostics"], "query-work failed to build")
        observations[name] = {
            "executable": compiler.file_digest(rebuild.regular(out)),
            "syntax": query_work(out, 64, 5, environment=clients.env),
            "scalar": query_work(out, 64, 5, scalar=True, environment=clients.env),
        }
        check(rebuild.inventory(project) == inputs, "query-work build changed its package")
    # Reference counts and native executable identities can differ between
    # implementations. The two programs must run the same compiler queries.
    rebuild.write(clients.output / "query-measurements.json", observations)
    clients.record("compiler-query-work", [
        {mode: row[mode]["work"] for mode in ("syntax", "scalar")} for row in observations.values()
    ])


def samples(clients, project):
    """Keep the language tour together so opaque consumers can see their providers."""
    project.mkdir()
    for file in sorted((compiler.ROOT / "samples").glob("*.fai")):
        shutil.copyfile(rebuild.regular(file), project / file.name)
    inventory = rebuild.inventory(project)
    check({"Streams.fai", "InterfaceScopes.fai", "Opaque.fai", "OpaqueClient.fai", "Operators.fai"} <= inventory.keys(),
          "missing language samples")
    clients.pair("sample-check", project, "check", "--no-examples")
    symbols = clients.pair("sample-symbols", project, "query", "symbols")
    signatures = {row["path"]: row["signature"] for row in symbols["symbols"]}
    check("Stream Bytes {}" in signatures["HttpDemo.handle"]
          and signatures["NativeProcess.main"].endswith("/ { Console, Process }"),
          "incorrect inferred result or effect labels")
    outline = clients.pair("sample-foreign-outline", project, "query", "outline", "NativeCapability")
    bindings = {node["symbol"]["path"] for node in outline["outline"]}
    native = {name for name in signatures if name.startswith("NativeCapability.")}
    check("NativeCapability.processCapability" in bindings and bindings < native
          and native - bindings == {"NativeCapability.getProcessId"},
          "a foreign declaration belongs in symbols but has no binding in the outline")
    result = clients.pair("sample-format", project, "fmt", "--check")
    check(result["changed"] == [], "language samples are not canonical")
    answer = clients.pair("sample-stream", project, "run", "Streams.fai", structured=False)
    check(answer == "120\n", "incorrect stream example output")
    answer = clients.pair("sample-scopes", project, "run", "InterfaceScopes.fai", structured=False)
    check(answer == "42\n", "an enclosing service displaced the inner instance")
    children = clients.pair("sample-inner-callees", project, "query", "callees", "InterfaceScopes.Inner.run")
    inner = "InterfaceScopes.Inner.service"
    refs = clients.pair("sample-inner-refs", project, "query", "refs", inner)
    check([edge["symbol"]["path"] for edge in children["edges"]] == [inner],
          "the inner method uses an enclosing instance")
    edge, = children["edges"]
    site, = edge["sites"]
    span = site["span"]
    text = (project / "InterfaceScopes.fai").read_bytes()
    check(refs["target"] == edge["symbol"] and not refs["truncated"] and refs["references"] == [site]
          and span["file"] == "InterfaceScopes.fai" and text[span["byteStart"]:span["byteEnd"]] == b"service",
          "the nested declaration and its use have different identities")
    tests = clients.pair("sample-row-offsets", project, "test", "--seed", "42", "--match",
                         "sumWeights", "TailLoops.fai")
    check(tests["total"] == tests["passed"] == 2, "missing empty or concrete row invocation")
    full = clients.pair("sample-tests", project, "test", "--seed", "42", "--count", "128", "--deny-focused")
    check_sample_tests(full)
    check(rebuild.inventory(project) == inventory, "sample sources changed during comparison")


def check_sample_tests(report):
    """A filtered replay or a lost named suite cannot establish sample coverage."""
    summary = report["summary"]
    kinds = Counter(event["kind"] for event in report["events"])
    statuses = Counter(event["status"] for event in report["events"])
    skipped = [event.get("reason") for event in report["events"] if event["status"] == "skipped"]
    check(report["ok"] and summary["total"] == len(report["events"])
          and summary["examples"] == kinds["example"] >= 159 and summary["properties"] == kinds["forall"] >= 22
          and summary["named"] == kinds["test"] >= 4 and summary["skipped"] == 1
          and statuses == {"passed": summary["passed"], "skipped": 1}
          and summary["filteredOut"] == 0 and skipped == ["demonstrates an intentional skip"],
          "incomplete language sample results")


def store(clients, project):
    """A direct concatenation must still name its Prelude function in source queries."""
    project.mkdir()
    for file in sorted((compiler.ROOT / "samples/store").glob("*.fai")):
        shutil.copyfile(rebuild.regular(file), project / file.name)
    catalog = (project / "Catalog.fai").read_bytes()
    symbols = clients.pair("store-symbols", project, "query", "symbols")
    check(any(item["path"] == "Catalog.label" for item in symbols["symbols"]), "missing product label")
    uses = clients.pair("store-operators", project, "query", "callees", "Catalog.label")
    sites = [site["span"] for edge in uses["edges"] if edge["symbol"]["path"] == "Prelude.++"
             for site in edge["sites"]]
    expected = [m.span() for m in re.finditer(rb"\+\+", catalog)]
    check(len(expected) == 3 and [(s["byteStart"], s["byteEnd"]) for s in sites] == expected,
          "incorrect operator coordinates")
    refs = clients.pair("store-references", project, "query", "refs", "Prelude.++")
    check([item["span"] for item in refs["references"] if item["span"]["file"] == "Catalog.fai"] == sites,
          "operator references and call sites disagree")
    answer = clients.pair("store-jit", project, "run", "Storefront.fai", structured=False)
    check(answer == "Apple (food): 1.8\n", "incorrect store output")
    output = project / ("store" + SUFFIX)
    clients.pair("store-aot", project, "build", "Storefront.fai", "--out", output)
    check(process([output], project, clients.env).stdout == answer.encode(), "store builds disagree")
    tests = clients.pair("store-tests", project, "test", "--seed", "42", "--count", "128", "--deny-focused")
    check(tests["total"] == tests["passed"] >= 4 and tests["summary"]["properties"] >= 1,
          "missing store examples or property")


def editor_scenario(clients, project, encoding):
    write(project / "Arithmetic.fai", ARITHMETIC)
    write(project / "Client.fai", CLIENT)
    observations = [bootstrap_editor.scenario(tool, project, clients.env, encoding)
                    for tool in clients.tools]
    clients.record(f"editor-{encoding}", observations)


def qualify(reference, candidate, folder):
    output = folder / "compatibility"
    output.mkdir()
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else "/tmp" if sys.platform == "darwin" else None
    with tempfile.TemporaryDirectory(prefix="fai-b-", dir=base) as tmp:
        root = Path(tmp).resolve()
        clients = Clients(reference, candidate, environment(root), output)
        for run, name in ((commands, "workspace"), (capability_queries, "capabilities"),
                          (preview_edits, "preview"), (runtime_transfers, "transfers"),
                          (numeric_callbacks, "numeric-callbacks"),
                          (entry_points, "entry"), (reachability, "reachability"),
                          (test_reports, "tests"), (generators, "generators"),
                          (deadlines, "deadlines"), (active_edit, "active"),
                          (packages, "packages"), (native_inputs, "native"), (libraries, "libraries"),
                          (samples, "samples"), (store, "store"), (compiler_project, "compiler"),
                          (compiler_build, "compiler-build"), (query_benchmark, "query-work"),
                          (package_catalog, "catalog")):
            clients.run(name, run, root / name)
        project = root / "editor"
        for encoding in ("utf-8", "utf-16"):
            clients.run("editor-" + encoding, lambda c, p, e=encoding: editor_scenario(c, p, e), project)
        clients.pair("recovery", project, "check", "--no-examples", direct=True)
    return clients.verified()
