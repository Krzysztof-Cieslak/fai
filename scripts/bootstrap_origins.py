"""Bind synthetic resolution fixtures to literal sources in the separate test executable."""

import hashlib
import re

from bootstrap_native import check
import bootstrap_observations as obs
import bootstrap_rebuild as rebuild


KINDS = {"originResolution": "fai-resolve", "originTypes": "fai-types"}
NAMES = {"A": "TextCells", "B": "TerminalHost", "Bool": "TextCells", "M": "TextCells", "Prelude": "Prelude"}


def spelling(text, standard):
    """Relocate synthetic library names and retain a partial map of UTF-8 boundaries."""
    source = text.encode()
    header = re.match(rb"module ([A-Za-z]+)\n", source)
    check(header, "missing fixture module header")
    old = header[1].decode()
    check(old in (NAMES if standard else ("M", "User")), "unexpected fixture module")
    new = NAMES[old] if standard else old
    rewritten = bytearray()
    positions = {}

    def copy(start, end):
        for i in range(start, end + 1):
            positions[len(rewritten) + i - start] = i
        rewritten.extend(source[start:end])

    copy(0, header.start(1))
    rewritten.extend(new.encode())
    start = header.end(1)
    for use in re.finditer(rb"A\.", source):
        copy(start, use.start())
        rewritten.extend(b"TextCells")
        start = use.start() + 1
    copy(start, len(source))
    identity = [standard, hashlib.sha256(source).hexdigest(), hashlib.sha256(rewritten).hexdigest()]
    return identity, positions, ("\0standard:" + new if standard else old + ".fai")


def identify(case):
    focus = case["focus"]
    sources = dict(case["files"])
    check(case["library"] == "origin" and case.get("query") and case["kind"] in KINDS
          and len(sources) == len(case["files"]) in (1, 2) and focus in sources
          and case["name"] in {"standard", "user"}, "invalid origin fixture")
    standard = case["name"] == "standard"
    text = sources.pop(focus)
    primary, positions, key = spelling(text, standard)
    check(focus == ("<std>/" if standard else "") + text.splitlines()[0][7:] + ".fai",
          "unexpected origin fixture label")
    files = [primary]
    for name, provider in sources.items():
        check(name in {"<std>/A.fai", "<std>/Prelude.fai"}
              and name == "<std>/" + provider.splitlines()[0][7:] + ".fai", "invalid origin provider")
        files.append(spelling(provider, True)[0])
    return files, positions, key


def index(rows):
    result = {rebuild.digest(row["files"]): row for row in rows}
    check(len(result) == len(rows) == 12, "incomplete or duplicate origin fixture set")
    return result


def measure(case, fixture):
    files, positions, path = identify(case)
    obs.same("origin fixture source identity", files, fixture["files"])
    obs.same("origin fixture observer", path, fixture["focus"])
    row = fixture["observation"]
    check(row["schemaVersion"] == 1 and row["ok"] == (not row["diagnostics"])
          and all(issue["path"] == path for issue in row["diagnostics"] + row["warnings"]),
          "invalid origin fixture reply")
    issues = obs.diagnostics(row, path)
    values = []
    for level, code, start, end, message in issues:
        check(0 <= start <= end and start in positions and end in positions, "invalid origin diagnostic range")
        if case["kind"] == "originTypes" or code.startswith("FAI2"):
            values.append([code, level, positions[start], positions[end], message.replace("TextCells.", "A.")])
    return {"fixture": fixture, "answer": sorted(values)}


def compare(case, evidence):
    """Compare each complete diagnostic, including its original primary range."""
    label = "type visibility" if case["kind"] == "originTypes" else "located resolution"
    obs.same(label, case["expected"], evidence["answer"])
    return {case["kind"]: 1}
