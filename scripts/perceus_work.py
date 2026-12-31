#!/usr/bin/env python3
"""Optional Linux work counts for a compiled compiler/perceus measure program."""

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from bootstrap_native import check


def symbol(name):
    # NativeLayout.direct uses this prefix for all signatures of the definition.
    return "ff_" + hashlib.sha256(name.encode()).hexdigest() + "_"


def calls(text, names):
    """Count entries into typed bodies, ignoring first-class adapters.

    Callgrind can separate a recursive call into contexts marked '2, '3, ...
    The call into the adapter and the one into its target are the same visit.
    """
    labels = {symbol(name): name for name in names}
    visits = Counter()
    target = None
    summary = totals = None
    for line in text.splitlines():
        if line.startswith("cfn="):
            target = line[4:].split("'")[0]
        elif line.startswith("calls="):
            check(target is not None, "missing call target")
            name = labels.get(target[:68])
            if name and not target.endswith("_value"):
                visits[name] += int(line.split()[0][6:])
            target = None
        elif line.startswith("summary: "):
            check(summary is None, "multiple profiles")
            summary = int(line.split()[1])
        elif line.startswith("totals: "):
            totals = int(line.split()[1])
    check(summary and summary == totals, "incomplete Callgrind profile")
    return {name: visits[name] for name in names}


def profile(program, key, count, answer, names):
    env = os.environ.copy()
    env.pop("FAI_REPORT_ALLOCATIONS", None)
    env.pop("FAI_REPORT_RSS", None)
    env["FAI_WORKERS"] = "1"
    with tempfile.TemporaryDirectory() as folder:
        log = Path(folder) / "work"
        command = ["valgrind", "--quiet", "--tool=callgrind", "--compress-strings=no",
                   "--compress-pos=no", f"--callgrind-out-file={log}", program, key, str(count)]
        run = subprocess.run(command, env=env, capture_output=True, check=True, timeout=120)
        check(not run.stderr and run.stdout == f"{answer}\n".encode(),
              f"{key} {count}: expected {answer}, got {run.stdout!r} {run.stderr[:300]!r}")
        return calls(log.read_text(), names)


def carries(n):
    """Total pair transfers building a one-ended deque of size n from empty."""
    total = 0
    while n > 4:
        n = (n - 3) // 2
        total += n
    return total


def deques(program):
    names = ["Deque.carryElements", "Deque.carryBlocks", "Deque.borrowElements", "Deque.borrowBlocks"]
    for h in (4, 6, 8, 10, 12):
        width = 4 * (2**h - 1)
        initial = carries(width)
        for kind, policy, count in (("deque", "linear", 64), ("deque", "fork", 1),
                                    ("deque", "fork", 64), ("reversed", "keep", 64),
                                    ("removed", "fork", 64), ("rebuild", "fork", 8)):
            key = f"{kind}:{policy}:{width}"
            tips = count * (count + 1) // 2
            depth = tips if policy == "linear" else count
            answer = (count + 1) * width + (tips + depth if kind != "removed" else -depth)
            visits = profile(program, key, count, answer, names)
            pushed = visits[names[0]] + visits[names[1]] - initial
            pulled = visits[names[2]] + visits[names[3]]
            if policy == "linear":
                expected = carries(width + count) - initial
            elif kind == "rebuild":
                expected = count * carries(width + 1)
                check(pushed > count * h, "full rebuild escaped the carry budget")
            elif kind == "removed":
                expected = 0
            else:
                expected = count * h
            borrows = count * (h - 1) if kind == "removed" else 0
            check((pushed, pulled) == (expected, borrows),
                  f"{key} {count}: expected {expected} carries and {borrows} borrows, got {visits}")
            yield {"key": key, "edits": count, "answer": answer, "calls": visits,
                   "initialCarries": initial, "carries": pushed, "borrows": pulled}


def additional(program, key, count, zero, answer, names):
    """Count the same input construction separately from the additional edits."""
    base = profile(program, key, 0, zero, names)
    visits = profile(program, key, count, answer, names)
    extra = {name: visits[name] - base[name] for name in names}
    check(min(extra.values()) >= 0, f"{key}: setup changed: {base} -> {visits}")
    return {"key": key, "edits": count, "answer": answer, "calls": visits,
            "setup": base, "additional": extra}


def trees(program):
    count = 64
    for height in (1, 2, 3):
        for offset in (0, 1):
            key = f"vector:fork:{32**height + offset}"
            answer = count * (count + 1) // 2
            visits = profile(program, key, count, answer, ["Vector.set", "Vector.put"])
            check(visits == {"Vector.set": count, "Vector.put": (height + offset) * count},
                  f"{key}: expected one visit per level, got {visits}")
            yield {"key": key, "edits": count, "answer": answer, "calls": visits}

    for width in (62, 1022, 4094):
        for name in ("heap", "related"):
            key = f"{name}:fork:{width}"
            other = 1 if name == "heap" else width + 1
            answer = width + count * (width + other)
            row = additional(program, key, count, width, answer,
                             ["PriorityQueue.mergeUnder", "PriorityQueue.merge"])
            # Each nonempty comparison descends one right spine. Each
            # public merge has one further call with an empty input.
            comparisons = row["additional"]["PriorityQueue.mergeUnder"]
            limit = (width + 1).bit_length() + (other + 1).bit_length() - 3
            check(count <= comparisons <= limit * count and
                  row["additional"]["PriorityQueue.merge"] == comparisons + count,
                  f"{key}: inconsistent merge visits: {row}")
            yield row

        # These are entries into balancing and minimum-promotion helpers.
        # A tail loop inside a helper does not create another call.
        for name, change in (("dict", 0), ("set", 1), ("removeMiddle", -1)):
            key = f"{name}:fork:{width}"
            if name == "dict":
                row = additional(program, key, count, 0, count * (count + 1) // 2,
                                 ["Dict.descend", "Dict.balance"])
                check(row["setup"]["Dict.balance"] and
                      row["additional"] == {"Dict.descend": count, "Dict.balance": 0},
                      f"{key}: replacing a value required rebalancing: {row}")
            else:
                answer = width + count * (width + change)
                row = additional(program, key, count, width, answer, ["Set.balance", "Set.takeMin"])
                check(row["additional"]["Set.takeMin"] == (count if change < 0 else 0)
                      and row["additional"]["Set.balance"] > 0,
                      f"{key}: missing rotation or promotion path: {row}")
            yield row


def hashes(program):
    # Both start with eight slots. Every second doubling of HashSet is
    # also a growth point of HashDict, which quadruples its capacity.
    count = 64
    tips = count * (count + 1) // 2
    for module, add in (("HashDict", "hashDict"), ("HashSet", "hashSet")):
        grow = module + ".rehash"
        entry = module + ".placeEntry"
        hit = "overwrite" if module == "HashDict" else "duplicate"
        for width in (96, 384, 1536):
            for kind, policy in ((add, "linear"), (add, "fork"), (hit, "fork")):
                key = f"{kind}:{policy}:{width}"
                depth = count if policy == "fork" else tips
                change = tips + depth if kind == add else count if kind == "overwrite" else 0
                answer = width * (count + 1) + change
                row = additional(program, key, count, width, answer, [grow, entry, module + ".insert"])
                work = row["additional"]
                limit = 1 if policy == "linear" else count
                # A hit currently can resize before probing. Allow an
                # implementation that avoids the unnecessary growth.
                check(work[module + ".insert"] == count and work[entry] == width * work[grow]
                      and (work[grow] == limit or (kind == hit and work[grow] == 0)),
                      f"{key}: unexpected table growth: {row}")
                yield row

        key = "shift" + module.removeprefix("Hash") + ":fork:6"
        visits = profile(program, key, count, 6 + 5 * count, [module + ".keepInPlace"])
        check(visits[module + ".keepInPlace"] == 5 * count, f"{key}: missed the wrapping cluster")
        yield {"key": key, "edits": count, "answer": 6 + 5 * count, "calls": visits}

    row = additional(program, "update:fork:96", count, 96, 96 + count * 97,
                     ["HashDict.rehash", "HashDict.updateIndex"])
    check(row["additional"] == {"HashDict.rehash": 0, "HashDict.updateIndex": count},
          f"updateOr should probe once per hit without growth: {row}")
    yield row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("program", type=Path, help="unstripped native measure executable")
    program = parser.parse_args().program.resolve(strict=True)
    for group in (deques, trees, hashes):
        for row in group(program):
            print(json.dumps(row), flush=True)


if __name__ == "__main__":
    main()
