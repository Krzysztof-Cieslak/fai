"""Stable corpus enumeration and streaming comparisons for the Fai compiler."""

from itertools import zip_longest
import json
from pathlib import Path
import subprocess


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
