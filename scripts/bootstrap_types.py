"""Compare the structural types of the compiler's own definitions and local binders."""

import json
import subprocess
import tempfile
from pathlib import Path

from bootstrap_native import check
from bootstrap_observations import Difference, same, solved
import bootstrap_rebuild as rebuild
import bootstrap_scalar as scalar
import compiler


def record(tree):
    if tree[0] != "apply" or not tree[1].startswith(("#=", "#+")):
        return None
    labels = tree[1][2:].split(",") if len(tree[1]) > 2 else []
    children = tree[2]
    width = len(labels)
    check(all(labels) and labels == sorted(set(labels)) and len(children) == width + int(tree[1][1] == "+"),
          "noncanonical record in compiler type observation")
    return dict(zip(labels, children[:width], strict=True)), children[width:]


def validate(trees, *, rust):
    """Rust numbers each kind independently. Fai uses one space for all variables."""
    pending = [(tree, "value") for tree in trees]
    kinds = {}
    while pending:
        node, kind = pending.pop()
        check(isinstance(node, list) and node, "invalid compiler type tree")
        if node[0] == "parameter":
            check(len(node) == 2, "invalid type parameter")
            identifier = node[1]
            if rust:
                check(isinstance(identifier, list) and len(identifier) == 2 and identifier[0] == kind,
                      "missing or invalid Rust variable kind")
                identifier = identifier[1]
            check(type(identifier) is int and identifier >= 0, "invalid type variable number")
            if not rust:
                check(kinds.setdefault(identifier, kind) == kind, "inconsistent Fai variable kind")
            continue
        check(len(node) == 3 and node[0] == "apply" and isinstance(node[1], str)
              and node[1] and isinstance(node[2], list), "invalid type application")
        _, head, args = node
        check(kind != "row", "noncanonical open row tail")
        check(head.startswith("!") == (kind == "effect"), "misplaced effect row")
        if kind == "effect":
            labels = head[1:].split(",") if len(head) > 1 else []
            check(all(labels) and labels == sorted(set(labels)) and len(args) <= 1
                  and (not args or (labels and isinstance(args[0], list) and args[0][:1] == ["parameter"])),
                  "invalid effect row")
            pending.extend((arg, "effect") for arg in args)
        elif head == "->":
            check(len(args) == 3, "invalid compiler arrow")
            pending.extend(zip(args, ("value", "effect", "value"), strict=True))
        else:
            row = record(node)
            if row and row[1]:
                pending.append((args[-1], "row"))
                args = args[:-1]
            pending.extend((arg, "value") for arg in args)


def bind(template, actual, mapping):
    """Find one Fai-to-Rust substitution. A shared variable has one image across the entire vector."""
    if template[0] == "parameter":
        index = template[1]
        same("inconsistent substitution for a shared variable", mapping.setdefault(index, actual), actual)
        return
    check(actual[0] == "apply", "Rust has a free variable at a concrete Fai type")
    row = record(template)
    if row and row[1]:
        target = record(actual)
        check(target is not None and row[0].keys() <= target[0].keys(), "missing required record field")
        fields, tail = target
        for key, ty in row[0].items():
            bind(ty, fields[key], mapping)
        extra = sorted(fields.keys() - row[0].keys())
        # A split row tail contains exactly the extra labels, plus the
        # original open tail if there was one. Keep the empty closed row.
        residual = (tail[0] if tail and not extra else
                    ["apply", actual[1][:2] + ",".join(extra), [fields[k] for k in extra] + tail])
        bind(row[1][0], residual, mapping)
        return
    same("type constructor", template[1], actual[1])
    for left, right in zip(template[2], actual[2], strict=True):
        bind(left, right, mapping)


def substitute(template, mapping):
    """Rebuild the complete target from the source variables, including canonical row order."""
    if template[0] == "parameter":
        return mapping[template[1]]
    row = record(template)
    if row and row[1]:
        residual = substitute(row[1][0], mapping)
        if residual[0] == "apply":
            more = record(residual)
            check(more is not None and row[0].keys().isdisjoint(more[0]), "incompatible record tail")
            fields = {key: substitute(value, mapping) for key, value in row[0].items()}
            fields.update(more[0])
            labels = sorted(fields)
            return ["apply", residual[1][:2] + ",".join(labels), [fields[k] for k in labels] + more[1]]
    return ["apply", template[1], [substitute(child, mapping) for child in template[2]]]


def compare_vector(names, rust, fai):
    # The signature and body are separate Rust queries. Within a body,
    # alpha-rename the entire vector once, preserving every repeated local.
    validate(rust, rust=True)
    validate(fai, rust=False)
    actual, template = solved(rust), solved(fai)
    if template == actual:
        return None
    mapping = {}
    for left, right in zip(template, actual, strict=True):
        bind(left, right, mapping)
    rebuilt = [substitute(entry, mapping) for entry in template]
    same("reconstructed Rust type vector", actual, rebuilt)
    changes = set()
    variables = []
    for ty in mapping.values():
        if ty[0] == "parameter":
            variables.append(ty[1])
        elif record(ty) is not None:
            changes.add("record")
        else:
            changes.add("concrete")
    if len(variables) > len(set(variables)):
        changes.add("sharing")
    check(changes, "a variable renaming cannot justify a type difference")
    return {"fai": rebuild.digest([names, template]), "rust": rebuild.digest([names, actual]),
            "changes": sorted(changes), "substitution": [mapping[i] for i in range(len(mapping))]}


def compare(reference, candidate):
    check(reference and reference.keys() == candidate.keys(), "different compiler definition sets")
    slots, exported, differences = 0, 0, {}
    for name in sorted(reference):
        left, right = reference[name], candidate[name]
        check(left["visibility"] in {"public", "internal", "private"}, "unknown compiler visibility")
        external = left["visibility"] != "private"
        exported += external
        rust = sorted(left["locals"], key=lambda item: item[0])
        fai = sorted(((slot, ty) for (slot, _), ty in zip(right["locals"], right["solved"], strict=True)),
                     key=lambda item: item[0])
        labels = [slot for slot, _ in rust]
        same(f"{name}: local bindings", labels, [slot for slot, _ in fai])
        slots += len(labels)
        vectors = {"signature": ([], [left["value"]], [right["value"]]),
                   "locals": (labels, [ty for _, ty in rust], [ty for _, ty in fai])}
        for part, args in vectors.items():
            try:
                proof = compare_vector(*args)
            except (Difference, ValueError) as exc:
                raise ValueError(f"{name} {part}: {exc}") from exc
            if proof:
                check(part != "signature" or not external, f"{name}: different exported signature")
                differences.setdefault(name, {})[part] = proof
    counts = {part: sum(part in entries for entries in differences.values()) for part in ("signature", "locals")}
    return {"definitions": len(reference), "exported": exported, "binders": slots, "specialized": counts,
            "exactSignatures": len(reference) - counts["signature"], "exactBodies": len(reference) - counts["locals"],
            "proofs": rebuild.digest(differences)}, differences


def inventory(differences):
    """Changing either type vector in a reviewed difference requires a new review."""
    lines = ["Definition\tObserved types\tSubstitution\tFai vector SHA-256\tRust vector SHA-256"]
    for name, parts in sorted(differences.items()):
        for part, entry in sorted(parts.items()):
            lines.append("\t".join((name, part, ",".join(entry["changes"]), entry["fai"], entry["rust"])))
    return "\n".join(lines) + "\n"


def read(path):
    def unique(pairs):
        result = dict(pairs)
        check(len(result) == len(pairs), f"duplicate key in {path.name}")
        return result
    return json.loads(rebuild.regular(path).read_bytes(), object_pairs_hook=unique)


def verify(directory, host, sources, approved):
    reference, candidate = read(directory / "rust.json"), read(directory / "fai.json")
    check(type(reference["schemaVersion"]) is int and type(candidate["schemaVersion"]) is int
          and reference["schemaVersion"] == candidate["schemaVersion"] == 1 and reference["compiler"] == host
          and candidate["ok"] is True and not candidate["diagnostics"] and not candidate["warnings"],
          "unverified compiler type inputs")
    same("compiler type source inventory", sources, read(directory / "sources.json"))
    summary, proofs = compare(reference["definitions"], candidate["bindings"])
    same("compiler type substitutions", proofs, read(directory / "substitutions.json"))
    ledger = directory / "type-specializations.tsv"
    check(ledger.read_bytes() == inventory(proofs).encode() and compiler.file_digest(ledger) == approved,
          "unreviewed compiler type generalization")
    return {**summary, "inputs": rebuild.digest(sources), "rust": rebuild.digest(reference["definitions"]),
            "fai": rebuild.digest(candidate["bindings"]), "inventory": approved}


def qualify(root, inputs, tools, oracle, directory):
    directory.mkdir()
    sources = [inputs.sources / name.removeprefix("/src/") for name in rebuild.source_args(inputs.files)]
    rebuild.write(directory / "sources.json", inputs.files)
    reference = subprocess.run([oracle, "bindings", *sources], capture_output=True, timeout=600)
    (directory / "rust.json").write_bytes(reference.stdout)
    check(reference.returncode == 0 and not reference.stderr,
          f"Rust compiler type observation failed: {reference.stderr[:400]!r}")

    def driver(_, mode, work):
        return tools("workspace", mode, work)

    with tempfile.TemporaryDirectory(dir=directory) as tmp:
        with scalar.session(driver, Path(tmp) / "work") as process:
            actual, _ = scalar.exchange(process, "inspect", ["-", *sources], timeout=600, limit=128 << 20)
    rebuild.write(directory / "fai.json", actual)
    check(actual.get("ok") is True, f"compiler type inspection failed: {str(actual.get('diagnostics'))[:400]}")
    expected = read(directory / "rust.json")
    _, proofs = compare(expected["definitions"], actual["bindings"])
    rebuild.write(directory / "substitutions.json", proofs)
    (directory / "type-specializations.tsv").write_bytes(inventory(proofs).encode())
    approved = compiler.file_digest(root / "bootstrap/type-specializations.tsv")
    del expected, actual, reference, proofs
    return verify(directory, inputs.metadata["compiler"], inputs.files, approved)
