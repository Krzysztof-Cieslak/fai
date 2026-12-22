"""Stable corpus enumeration and streaming comparisons for the Fai compiler."""

from itertools import zip_longest
import json
from pathlib import Path
import random
import subprocess
import tempfile


def discover(root):
    """Use repository-relative UTF-8 names. Each syntax input has its own module scope."""
    names = subprocess.check_output(
        ["git", "ls-files", "-z", "--", "*.fai"], cwd=root).decode().split("\0")
    files = sorted(set(names) - {""})
    if not files:
        raise ValueError("no tracked Fai sources")
    for name in files:
        file = root / name
        if not file.is_file() or file.is_symlink():
            raise ValueError(f"missing or nonregular corpus input: {name}")
    return files


def difference(expected, actual, path=""):
    """Locate the first unequal field, keeping details useful for very large syntax trees."""
    if type(expected) is type(actual):
        if isinstance(expected, dict):
            if expected.keys() != actual.keys():
                return f"{path}: different fields {sorted(expected.keys() ^ actual.keys())}"
            for field in sorted(expected):
                if delta := difference(expected[field], actual[field], f"{path}.{field}"):
                    return delta
            return None
        if isinstance(expected, list):
            for index, (left, right) in enumerate(zip(expected, actual)):
                if delta := difference(left, right, f"{path}[{index}]"):
                    return delta
            if len(expected) != len(actual):
                return f"{path}: expected {len(expected)} entries, got {len(actual)}"
            return None
        if expected == actual:
            return None
        if isinstance(expected, str):
            changed = next(i for i, (left, right) in enumerate(zip_longest(expected, actual))
                           if left != right)
            path += f" at character {changed}"
            expected = expected[max(changed - 20, 0):changed + 60]
            actual = actual[max(changed - 20, 0):changed + 60]
    return f"{path}: expected {str(expected)[:120]!r}, got {str(actual)[:120]!r}"


def observations(stream):
    header = json.loads(next(stream, "null"))
    if not isinstance(header, dict) or header.get("schemaVersion") != 1 or not header.get("compiler"):
        raise ValueError("missing or incompatible observation header")
    previous = ""
    for line in stream:
        row = json.loads(line)
        if not isinstance(row, dict) or not isinstance(row.get("path"), str) or row["path"] <= previous:
            raise ValueError(f"expected a unique, sorted path after {previous!r}")
        if not row.get("sha256") or not isinstance(row.get("observation"), dict) or not row["observation"]:
            raise ValueError(f"incomplete observation for {row['path']}")
        previous = row["path"]
        yield row
    if not previous:
        raise ValueError("empty observation stream")


def compare(reference: Path, candidate: Path):
    """Compiler identities may differ. Source identities and observations must agree."""
    count = 0
    with reference.open(encoding="utf-8") as left, candidate.open(encoding="utf-8") as right:
        for expected, actual in zip_longest(observations(left), observations(right)):
            if expected is None:
                raise ValueError(f"unexpected input {actual['path']}")
            if actual is None:
                raise ValueError(f"missing input {expected['path']}")
            if delta := difference(expected, actual):
                raise ValueError(f"{expected['path']}: {delta}")
            count += 1
    return count


def generated_sources():
    """Exercise recovery, lexical limits and changes to the offending token's byte offset."""
    yield ""
    yield "(* unterminated (* nested *)"
    yield "module M\r\n/// 😀\r\nlet c = '\\u{110000}'\r\nlet next = 'λ'\r\n"
    yield 'module M\nlet x = "a\\q\\u{d800}\\u{fffffffffff}"\nlet ok = true'
    yield "module M\nlet n = 0b" + "1" * 65 + "\nlet m = 18446744073709551616"
    for n in (126, 127, 128, 255, 256, 257, 10_000):
        yield "module M\nlet x = " + "(" * n + "1" + ")" * n + "\nlet after = 1"
        yield "module M\nlet x = f" + " x" * n + "\nlet after = 1"
        yield "module M\ntype A = " + "Int -> " * n + "Int\nlet after = 1"
    rng = random.Random(42)
    tokens = ("let type interface module public import example forall match with | -> "
              "fun if then else = e 23 4.5 0b1 'x () a B ( ) {} [ ] [| |] _ \"é\" "
              "123_ # / + -- _ - : . 😀").split() + ["\n", "\n  ", "\r\n", "   "]
    for _ in range(512):
        prefix = rng.choice(["let f x = ", "type A = ", "public f : ", "",
                             "let f x = match x with | "])
        yield "module Mutated\n" + prefix + " ".join(rng.choices(tokens, k=rng.randint(1, 60))) + \
              "\nlet after = 1\n"


def generate(root, directory):
    directory.mkdir(parents=True, exist_ok=True)
    result = []
    for i, source in enumerate(generated_sources()):
        path = directory / f"syntax-{i:04}.fai"
        path.write_bytes(source.encode())
        result.append(path.relative_to(root).as_posix())
    return result


def run_candidate(root, binary, paths, output):
    """Bound argument and result memory; assemble one ordered stream across batches."""
    with output.open("wb") as out:
        for offset in range(0, len(paths), 64):
            batch = paths[offset:offset + 64]
            with tempfile.TemporaryFile(dir=output.parent) as raw:
                subprocess.run([binary, "syntax", *batch], stdout=raw, cwd=root,
                               check=True, timeout=120)
                raw.seek(0)
                header = raw.readline()
                if json.loads(header) != {"schemaVersion": 1, "compiler": "fai-boot"}:
                    raise ValueError("unexpected compiler response")
                if not offset:
                    out.write(header)
                for name, line in zip(batch, raw, strict=True):
                    row = json.loads(line)
                    if row.get("path") != name or "error" in row:
                        raise ValueError(f"{name}: {row.get('error', 'out-of-order response')}")
                    out.write(line)


def check_formatting(root, binary, report):
    """Reparse and reformat every successfully formatted input in a separate invocation."""
    with tempfile.TemporaryDirectory(dir=report.parent) as tmp:
        directory = Path(tmp)
        files = []
        names = {}
        with report.open(encoding="utf-8") as source:
            for row in observations(source):
                formatted = row["observation"]["formatted"]
                if formatted is None:
                    continue
                target = directory / f"{len(files):08}.fai"
                target.write_bytes(formatted.encode())
                path = target.relative_to(root).as_posix()
                files.append(path)
                names[path] = row["path"]
        if not files:
            return 0
        second = directory / "formatted.jsonl"
        run_candidate(root, binary, files, second)
        with second.open(encoding="utf-8") as source:
            for row in observations(source):
                path = row["path"]
                if delta := difference((root / path).read_bytes().decode(),
                                       row["observation"]["formatted"]):
                    raise ValueError(f"{names[path]}: formatter is not idempotent{delta}")
        return len(files)
