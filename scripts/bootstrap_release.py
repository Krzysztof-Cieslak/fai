#!/usr/bin/env python3
"""Check a private self-build against an explicitly supplied Fai 0.2.0 release."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import bootstrap
import bootstrap_compatibility as compatibility
from bootstrap_native import check
import bootstrap_portable as portable
import bootstrap_rebuild as rebuild
import compiler


# SHA-256 of the release.json asset attested for the annotated v0.2.0 tag.
# The asset contains the executable digest and complete build-info for each host.
MANIFEST = "e4b43055edd3f0f453e224e5f5fa46a2bb94afad105f167ecdf0693e820760a0"
COMMIT = "0917a19969d170b8a7b9fdc8ed890148e24b3d56"
HISTORY = "9cc0a7dfe4acc08b0cd9eb7bd73675b1b8f1bc3c90a4f8cce6c1f01af7e8a71d"
CHANGES = {
    "0415bb22066e2b757cedc581069af4f54457c6f6": "forwarded effects in local and expression types",
    "8d7dda9adf2e7b9a3aff7bbd0f74d828ea1b7586": "channel transfer of unique buffers",
    "c1b4998ee6fcaa2ca9e00e2147e1d812e3639a4b": "buffered send before starting the test receiver",
    "13114857a52ba3f95a0b9eddec8f2077b3f387ec": "structural kind dispatch for key comparisons and hashing",
    "6e3857331cc273ce33b5973c12476ab5b59e2699": "single owned argument on scheduled calls",
}

# Body, error code and source expression selected by the recursive equation.
# The last six inputs are controls on which both compilers should agree.
RECURSION = {
    "tuple": ("let bad x = (bad false, x)", "FAI3002", "(bad false, x)"),
    "list": ("let bad x = [bad x]", "FAI3002", "[bad x]"),
    "function": ("let bad x = fun y -> bad x", "FAI3002", "fun y -> bad x"),
    "record": ("let bad x = { field = bad x }", "FAI3002", "{ field = bad x }"),
    "parameter": ("let f x = f (x,x)", "FAI3002", "f (x,x)"),
    "argument": ("let f x = f false + x", "FAI3001", "f false + x"),
    "result": ("let f x = if f x then 1 else 0", "FAI3001", "if f x then 1 else 0"),
    "nullary": ("let bad = [bad]", "FAI3002", "[bad]"),
    "mutual": ("let first x = [second x]\nlet second y = first y", "FAI3002", "first y"),
    "peer-conflict": ("let first x = if second x then 1 else 0\nlet second y = first y", "FAI3001", "first y"),
    "caller": ("let bad x = (bad false, x)\nlet y = bad 42", "FAI3002", "(bad false, x)"),
    "block": ("let f x =\n  let y = f x\n  [y]", "FAI3002", "let y = f x\n  [y]\n"),
    "reverse": ("let second y = first y\nlet first x = [second x]", "FAI3002", "first y"),
    "valid": ("let f x = if x then 0 else f true", None, None),
    "valid-rows": ("let f x = if x.flag then x else f x", None, None),
    "occurs": ("let f x = x x", "FAI3002", "x x"),
    "signed": ("bad : Bool -> Int\nlet bad x = (bad false, x)", "FAI3004", "let bad x = (bad false, x)"),
    "err": ("let bad x = (bad x, x x)", "FAI3002", "x x"),
    "existing": ("let f n = if n = 0 then false else f (n - 1) + 1", "FAI3001", "f (n - 1) + 1"),
}
CONTROLS = {"valid", "valid-rows", "occurs", "signed", "err", "existing"}


def recursive_checks(clients, project):
    """Keep the known disagreements visible and check exact byte ranges on both compilers."""
    answers = {}
    for label, (body, code, term) in RECURSION.items():
        text = "module M\n// λ\n" + body + "\n"
        compatibility.write(project / "M.fai", text)
        expected = [] if code is None else [(code, term)]
        if label == "caller":
            expected.append(("FAI3001", "bad 42"))
        results = []
        for index, tool in enumerate(clients.tools):
            wanted = expected if index or label in CONTROLS else expected[1:]
            response = clients.invoke(tool, project, ["check", "--no-examples"], status=int(bool(wanted)))
            issues = response["diagnostics"]
            check(response["ok"] is (not wanted) and len(issues) == len(wanted), f"{label}: wrong equation count")
            for diagnostic, (error, expression) in zip(issues, wanted, strict=True):
                span = diagnostic["primary"]
                source = expression.encode()
                start = text.encode().index(source)
                check(diagnostic["code"] == error and diagnostic["severity"] == "error"
                      and (span["file"], span["byteStart"], span["byteEnd"]) == ("M.fai", start, start + len(source)),
                      f"{label}: wrong recursive diagnostic")
            symbols = clients.invoke(tool, project, ["query", "symbols"])
            check(symbols["symbols"] and not symbols["truncated"], f"{label}: missing editor declarations")
            results.append({"check": response, "symbols": symbols})
        released, candidate = results
        if label in CONTROLS:
            compatibility.equal(label, released, candidate)
        elif label == "parameter":
            for entry, ty in zip(results, ("'a * 'a -> 'b", "'a -> 'b"), strict=True):
                [symbol] = entry["symbols"]["symbols"]
                check(symbol["signature"] == ty, "wrong provisional recursive parameter")
        else:
            compatibility.equal(label, released["symbols"], candidate["symbols"])
        answers[label] = {"source": text, "release": released, "candidate": candidate}
    rebuild.write(clients.output / "recursive-equations.json", answers)


def changes(history):
    """Fail closed if the source range or the reviewed set of Rust changes differs."""
    check(rebuild.digest(history) == HISTORY, "different seed-to-release history")
    selected = {commit for commit, paths in history.items()
                if any(p.startswith("std/") or (p.startswith("crates/") and "/src/" in p
                       and not p.startswith("crates/fai-clif-adapter/")) for p in paths)}
    check(selected == CHANGES.keys(), "unreviewed Rust compiler changes")
    return {"commits": len(history), "paths": len({p for paths in history.values() for p in paths}),
            "history": HISTORY, "changes": CHANGES}


def source_audit(seed, folder):
    """Include transient paths and both sides of renames. Compare the actual SDK source bytes."""
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=compiler.ROOT, timeout=60)

    history = {}
    for line in git("log", "--no-renames", "--format=commit:%H", "--name-only", f"{seed}..{COMMIT}").decode().splitlines():
        if line.startswith("commit:"):
            key = line.removeprefix("commit:")
            history[key] = []
        elif line:
            history[key].append(line)
    history = {k: sorted(v) for k, v in history.items()}
    summary = changes(history)
    rebuild.write(folder / "history.json", history)
    sources = git("ls-tree", "-r", "--name-only", COMMIT, "--", "std").decode().splitlines()
    earlier = {p[4:]: hashlib.sha256(git("show", f"{COMMIT}:{p}")).hexdigest() for p in sources}
    current = rebuild.inventory(compiler.ROOT / "std")
    check(earlier.keys() == current.keys(), "different standard modules")
    different = {p: [sha, current[p]] for p, sha in earlier.items() if sha != current[p]}
    # Only five private transport annotations and their comment changed.
    check(different == {"networking/Http.fai": [
        "015136601c9592308a44ce3f9077bebb47425c4b5a90f8a278c619e91b74f0a4",
        "650d90dfa8e001a146a1c04688f0346261cf776e23e3a68e22a86c5e4321b07e",
    ]}, "unreviewed standard-library differences")
    return {**summary, "standard": earlier, "changed": different}


def released(manifest, binary, host):
    check(compiler.file_digest(rebuild.regular(manifest)) == MANIFEST, "wrong release manifest")
    data = json.loads(manifest.read_bytes())
    check(data["schemaVersion"] == 1 and data["kind"] == "fai-compiler" and data["tag"] == "v0.2.0"
          and data["commit"] == COMMIT and host in data["targets"], "unexpected Rust compiler release")
    asset = data["targets"][host]
    check(compiler.file_digest(rebuild.regular(binary)) == asset["compiler"]["executableSha256"],
          "different release executable")
    info = json.loads(portable.command([binary, "build-info"]).stdout)
    check(info == asset["buildInfo"] and info["profile"] == "release" and info["target"] == host
          and info["version"] == "0.2.0", "different release build information")
    return asset


def installed(kit, host, files):
    """The candidate, SDK and adapter must belong to one installation of these Fai sources."""
    index = rebuild.regular(kit / "candidate.json")
    manifest = json.loads(index.read_bytes())
    cli = rebuild.regular(kit / "bin" / ("fai" + portable.SUFFIX))
    image = rebuild.regular(kit / "libexec" / ("fai-compiler" + portable.SUFFIX))
    adapter = rebuild.regular(kit / "libexec" / ("fai-clif-adapter" + portable.SUFFIX))
    check(manifest["schemaVersion"] == 1 and manifest["target"] == host
          and compiler.file_digest(cli) == manifest["client"]
          and compiler.file_digest(image) == manifest["compiler"]
          and compiler.file_digest(adapter) == manifest["adapter"], "different candidate executables")
    sdk = bootstrap.validate_sdk(kit / "sdk", manifest["sdk"], host, "ci")
    sdk_sources = {k[4:]: v for k, v in sdk["files"].items() if k.startswith("std/")}
    check(sdk_sources == rebuild.inventory(compiler.ROOT / "std"), "different standard sources")
    expected = rebuild.digest([compiler.source_id(), files])
    check(sdk["compiler"]["sourceId"] == compiler.source_id()
          and manifest["hostToolBuildId"] == sdk["compiler"]["toolBuildId"]
          and manifest["sources"] == expected, "different candidate or SDK sources")
    info = json.loads(portable.command([cli, "build-info"]).stdout)
    check(info["toolBuildId"] == info["backendBuildId"] == compiler.file_digest(index)
          and info["sourceId"] == expected and info["target"] == host, "different candidate identity")
    return cli, image, adapter, manifest


def compare(reference, cli, folder):
    """Keep equal answers and independently specified candidate behavior separate."""
    results = folder / "comparisons"
    results.mkdir()
    with tempfile.TemporaryDirectory(prefix="fai-r-") as tmp:
        root = Path(tmp).resolve()
        clients = compatibility.Clients(reference, cli, compatibility.environment(root), results)
        clients.run("editor", compatibility.preview_edits, root / "preview")
        clients.run("transfers", compatibility.runtime_transfers, root / "transfers")
        clients.run("numbers", compatibility.numeric_callbacks, root / "numbers")
        clients.run("equations", recursive_checks, root / "equations")
        required = {"transfer-check", "transfer-forward", "transfer-execution",
                    *("preview-" + name for name, _, _ in compatibility.PREVIEWS)}
        check(not clients.failures and clients.observations.keys() == required,
              f"incomplete release comparisons: {sorted(clients.failures)}")
    numbers = json.loads(rebuild.regular(results / "numeric-callbacks.json").read_bytes())
    check(numbers == compatibility.numeric_expected(), "incomplete integer callback checks")
    equations = json.loads(rebuild.regular(results / "recursive-equations.json").read_bytes())
    check(set(equations) == RECURSION.keys(), "incomplete recursive equations")
    return {"paired": clients.observations, "numericCallbacks": numbers,
            "recursiveEquations": {"observations": rebuild.digest(equations), "cases": len(equations),
                                   "differences": sorted(RECURSION.keys() - CONTROLS)}}


def converged(first, second, third, pinned_first, pinned_second, two, three, control, candidate):
    """Verify both independent origins including the complete object and type inventories."""
    portable.identical(two, three)
    portable.identical(control, three)
    check(two["producer"] == compiler.file_digest(first)
          and control["producer"] == compiler.file_digest(pinned_first)
          and two["adapter"] == candidate["adapter"] and two["sdk"] == candidate["sdk"]
          and two["executable"] == compiler.file_digest(second)
          and second.read_bytes() == third.read_bytes() == pinned_second.read_bytes(),
          "released and pinned compilers did not converge")


def run(manifest, binary, kit):
    host = portable.configure(compiler.host()[0])
    revision = portable.source_revision(compiler.ROOT)
    subprocess.run(["git", "merge-base", "--is-ancestor", COMMIT, revision], cwd=compiler.ROOT,
                   check=True, timeout=60)
    release = released(manifest, binary, host)
    folder = rebuild.new_run(bootstrap.OUT, "release-comparison")
    print(f"Release comparison: {folder}", flush=True)
    project = folder / "compiler"
    compatibility.copy_compiler(project)
    files = rebuild.inventory(project / "src")
    inputs = rebuild.inventory(project)
    cli, image, adapter, candidate = installed(kit, host, files)
    seed = bootstrap.seed("ci", no_build=True, native=True)
    pin = json.loads((bootstrap.OUT / "seed/ci/manifest.json").read_bytes())
    audit = source_audit(pin["pin"]["revision"], folder)
    sdk = folder / candidate["sdk"]
    shutil.copytree(kit / "sdk", sdk)
    metadata = bootstrap.validate_sdk(sdk, candidate["sdk"], host, "ci")
    tools = portable.freeze_tools(folder / "tools", {"fai-clif-adapter": adapter, "bootstrap_client": cli})
    options = [binary, "--no-daemon", "--no-local", "--frozen", "-C", project]
    portable.command([*options, "fmt", "--check"])
    portable.command([*options, "check", "--no-examples"])
    first = portable.compiler_one(binary, project, folder)
    second, two = portable.generation(first, tools, sdk, metadata, host, folder, project / "src", "two")
    third, three = portable.generation(second, tools, sdk, metadata, host, folder, project / "src", "three")
    (folder / "pinned").mkdir()
    pinned = portable.compiler_one(seed, project, folder / "pinned")
    other, control = portable.generation(pinned, tools, sdk, metadata, host, folder, project / "src", "control")
    converged(first, second, third, pinned, other, two, three, control, candidate)
    # The original kit may have been linked on another machine. Use one
    # linker and SDK path for all three builds and exercise the new image.
    rebuilt, installation = portable.assemble(third, folder, sdk, metadata, tools, files)
    check(installation == {**candidate, "compiler": two["executable"]}, "different rebuilt installation")
    checks = compare(binary, rebuilt, folder)
    check(portable.source_revision(compiler.ROOT) == revision and rebuild.inventory(project) == inputs
          and rebuild.inventory(compiler.ROOT / "compiler/src") == files
          and installed(kit, host, files)[-1] == candidate and released(manifest, binary, host) == release
          and installed(rebuilt.parent.parent, host, files)[-1] == installation
          and compiler.file_digest(seed) == pin["sha256"],
          "release comparison inputs changed")
    bootstrap.validate_sdk(sdk, candidate["sdk"], host, "ci")
    report = {"schemaVersion": 1, "sourceRevision": revision,
              "inputs": inputs, "releaseCommit": COMMIT, "releaseManifest": MANIFEST,
               "release": release, "audit": audit, "candidate": candidate, "first": two["producer"], "seed": pin,
              "pinnedFirst": control["producer"], "installation": installation,
              "sameAsInputKit": image.read_bytes() == third.read_bytes(),
              "archive": compiler.file_digest(folder / "candidate.zip"),
              "objects": len(two["objects"]), "snapshot": two["snapshot"]["sha256"],
              "reports": {name: compiler.file_digest(folder / name / "generation.json")
                          for name in ("two", "three", "control")}, **checks}
    rebuild.write(folder / "report.json", report)
    print(f"Fai 0.2.0 and the pinned seed converge: {report['objects']} objects, {two['executable']}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path, help="the v0.2.0 release.json asset")
    parser.add_argument("binary", type=Path, help="extracted v0.2.0 compiler executable for this host")
    parser.add_argument("kit", type=Path, help="trusted, relocated self-built compiler directory")
    args = parser.parse_args()
    try:
        run(args.manifest.absolute(), args.binary.absolute(), args.kit.absolute())
    except (ValueError, OSError, KeyError, bootstrap.BootstrapError, subprocess.SubprocessError,
            compiler.BundleError) as error:
        print(f"release comparison: {error}", file=sys.stderr)
        sys.exit(1)
