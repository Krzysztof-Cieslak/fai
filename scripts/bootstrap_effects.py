"""Compare callback inference on generated applications in one changing module."""

from itertools import product, zip_longest
import json
import subprocess

from bootstrap_native import check
import bootstrap_scalar as scalar
import compiler


DIRECT = ("pure", "tick", "print", "k")
FORWARD = "(fun x -> k x)"
CLOCK = "(fun x -> const (k x) (tick ()))"
CONSOLE = "(fun x -> const (k x) (print ()))"


def applications():
    """Exercise shared variables with either argument supplying the first concrete effect."""
    for a, b in product((*DIRECT, "(fun _ -> ())", FORWARD, CLOCK), repeat=2):
        yield f"both {a} {b}"
        yield f"also {a} {b}"
        yield f"perform (Wait {a}) {b}"
        yield f"fun x -> both {a} {b}"
        yield f"(fun x -> both {a} {b}, 42)"
    for saved in ("both k", "both pure", "both tick", "both print",
                  "perform (Wait k)", "perform (Wait pure)", "perform (Wait tick)"):
        start = f"let part = {saved}\n"
        for a, b in product(DIRECT, repeat=2):
            yield start + f"let _ = part {a}\npart {b}"
            yield start + f"let use cb = part cb\nlet _ = use {a}\nuse {b}"
            yield start + f"let (run, _) = (part, 1)\nlet _ = run {a}\nrun {b}"
            yield start + f"let box = {{ run = part }}\nlet _ = box.run {a}\nbox.run {b}"
            yield start + f"let _ = part {a}\nfun x -> part {b}"


def producers():
    for body in ("write ()", "tick ()", "print ()", "k ()", "()", "const (write ()) (print ())",
                 "const (write ()) (tick ())", "const (write ()) (k ())", "const (print ()) (write ())",
                 "const (k ()) (write ())", "both write k", "both k write"):
        yield "k", f"Output (fun write -> {body})"
        yield "k", f"let send write = {body}\nOutput send"
        for ctx in ("ctx", "(empty ())", "(Pull k)", "(Pull tick)", "(Pull print)"):
            yield "k ctx", (f"let h item = Finish item (fun write -> {body})\n"
                            f"match pass h {ctx} with\n| Finish _ _ -> true")


def nested():
    for a, b in product((*DIRECT, FORWARD, CLOCK, CONSOLE), repeat=2):
        yield f"applyPair ({a}, {b})"
        yield f"applyFields {{ first = {a}, second = {b} }}"
        yield f"applyFields {{ second = {b}, first = {a} }}"
        yield f"next {a} (Store {b})"
        yield f"lift (fun write -> both {a} {b})"
        yield f"lift (fun write -> applyThree write {a} {b})"
        yield f"let done = both {a}\n{{ apply = fun _ -> done {b} }}"
    for a, b, c in product((*DIRECT, FORWARD), repeat=3):
        yield f"applyThree {a} {b} {c}"
        yield f"let f = applyThree {a}\nf {b} {c}"
        yield f"let f = applyThree {a} {b}\nf {c}"


def variance():
    for a, b in product((*DIRECT, FORWARD, CLOCK, CONSOLE), repeat=2):
        yield f"paired (Duo {a} {b})"
        yield f"paired (swapped (Duo {a} {b}))"
        yield f"withClock {a} {b}"
        yield f"let take = withClock {a}\ntake {b}"
        yield f"let _ = invoke {a}\ninvoke {b}"
        yield f"both (relay {a}) (relay {b})"
        yield f"callWith (fun run -> const (run ()) (invoke {a})) {b}"
        yield f"callWith (fun run -> both run {a}) {b}"
        yield f"let run = callWith (fun work -> both work {a})\nrun {b}"
        yield f"let d = Duo {a} {b}\nmatch d with\n| Duo x y -> callWith (both x) y"
        yield f"let g = relay {a}\nboth g {b}"
        yield f"callWith (both {a}) {b}"
        yield f"callWith (fun run -> withClock run {a}) {b}"
        yield f"let choose = withClock {a}\nlet _ = choose {b}\nchoose print"
        yield f"let r = {{ f = both {a} }}\nlet _ = r.f {b}\nr.f tick"
        yield f"let r = {{ f = both {a}, g = both {b} }}\nlet _ = r.f tick\nr.g print"


def batches(header):
    """Reuse names and byte ranges across edits, keeping each symbol reply below the CLI limit."""
    inputs = [("k", body) for body in applications()]
    inputs.extend(producers())
    inputs.extend(("k", body) for body in nested())
    inputs.extend(("k", body) for body in variance())
    check(len(inputs) == len(set(inputs)) == 2391, "missing or duplicate callback examples")
    for index in range(0, len(inputs), 50):
        source = bytearray(header)
        spans = {}
        for n, (parameters, body) in enumerate(inputs[index:index + 50]):
            name = f"case{n:02}"
            declaration = f"let {name} {parameters} =\n  " + body.replace("\n", "\n  ") + "\n"
            source.extend(b"\n")
            start = len(source)
            source.extend(declaration.encode())
            spans[name] = (start, len(source))
        yield bytes(source), spans


def compare(spans, path, diagnostics, symbols, reply):
    """Each rejected definition can have several ordered diagnostics on the same call."""
    check(all(row["schemaVersion"] == 1 for row in (diagnostics, symbols, reply))
          and reply["module"] == "Callbacks" and not symbols["truncated"] and not reply["warnings"],
          "missing or incomplete callback observations")
    expected = []
    for issue in diagnostics["diagnostics"]:
        site = issue["primary"]
        check(site["file"] == path.name and issue["severity"] == "error", "unexpected callback diagnostic")
        expected.append((issue["code"], site["byteStart"], site["byteEnd"], issue["message"]))
    observed = []
    for issue in reply["diagnostics"]:
        check(issue["path"] == str(path), "callback diagnostic from another input")
        observed.append((issue["code"], *issue["span"], issue["message"]))
    for left, right in zip_longest(expected, observed):
        check(left == right, f"callback diagnostics differ: {left!r} vs {right!r}")
    check(diagnostics["ok"] == reply["ok"] == (not expected), "inconsistent callback check result")
    reported = {}
    for code, start, end, message in observed:
        owners = [name for name, (lo, hi) in spans.items() if lo <= start < end <= hi]
        check(code == "FAI3001" and len(owners) == 1, "error outside a generated callback application")
        reported.setdefault(owners[0], []).append([code, start, end, message])
    signatures = {}
    for item in symbols["symbols"]:
        if item["name"] in spans:
            name = item["name"]
            check(item["path"] == "Callbacks." + name and name not in signatures, "ambiguous callback symbol")
            signatures[name] = item.get("signature")
    for name in spans:
        if name in reported:
            continue
        reference = signatures.get(name)
        actual = reply["bindings"].get("Callbacks." + name, {}).get("type")
        check(reference and reference == actual, f"{name}: reference {reference!r} vs inferred {actual!r}")
        reported[name] = reference
    return {name: reported[name] for name in spans}


def reference(binary, path, *args):
    command = [binary, "--no-daemon", "--no-local", "--offline", "--message-format=json",
               "-C", path.parent, *args]
    run = subprocess.run(command, capture_output=True, timeout=120)
    check(run.returncode in (0, 1) and not run.stderr, f"{path.name}: reference failed: {run.stderr[:400]!r}")
    reply = json.loads(run.stdout)
    check(run.returncode == (1 if args[0] == "check" and not reply["ok"] else 0),
          "unexpected reference exit code")
    return reply


def check_replay(previous, repeated, initial, restored):
    check(repeated == {**previous, "executions": 0, "edges": 0},
          "unchanged inspection did work or changed its results")
    check(restored["revision"] > repeated["revision"] and restored["executions"] > 0,
          "the reverted source did not start a new revision")
    for key in ("bindings", "diagnostics", "warnings", "ok"):
        check(restored[key] == initial[key], f"reverting the edits changed {key}")


def run(tools, binary, root, directory):
    directory.mkdir()
    path = directory / "Callbacks.fai"
    header = (root / "bootstrap/fixtures/effects/Callbacks.fai").read_bytes()
    records = []
    with scalar.session(lambda _, mode, work: tools("workspace", mode, work), directory / "session") as session:
        def inspect():
            return scalar.exchange(session, "inspect", ["-", path])[0]

        for source, spans in batches(header):
            path.write_bytes(source)
            diagnostics = reference(binary, path, "check", "--no-examples")
            symbols = reference(binary, path, "query", "symbols")
            reply = inspect()
            try:
                result = compare(spans, path, diagnostics, symbols, reply)
            except ValueError as error:
                raise ValueError(f"callback input {len(records)}: {error}") from error
            if not records:
                first = source, reply
            if records:
                check(reply["revision"] > records[-1]["revision"] and reply["executions"] > 0,
                      "a changed callback module did no work")
            records.append({"source": compiler.file_digest(path), "cases": result,
                            "revision": reply["revision"], "executions": reply["executions"]})
        repeated = inspect()
        initial, baseline = first
        path.write_bytes(initial)
        restored = inspect()
        check_replay(reply, repeated, baseline, restored)
    rejected = [value for row in records for value in row["cases"].values() if isinstance(value, list)]
    check(len(rejected) == 272 and sum(map(len, rejected)) == 276, "unexpected callback rejection coverage")
    return {"batches": records, "rejected": len(rejected), "diagnostics": sum(map(len, rejected))}
