#!/usr/bin/env python3
"""Check the compiler's IR against the native batches already built by Linux CI."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile

import bootstrap
from bootstrap_native import check, tool_identity
import bootstrap_rebuild as rebuild
import bootstrap_services as services
import bootstrap_verify as verify
import compiler


def verify_services(candidate, reference):
    root, out = bootstrap.ROOT, bootstrap.OUT
    report = json.loads((out / "reports/services.json").read_bytes())
    settings = json.loads((out / "reports/sdk-ci.json").read_bytes())
    sdk = out / "sdk" / settings["sdk"]
    metadata = bootstrap.validate_sdk(sdk, sdk.name, bootstrap.pin()["target"], "ci")
    adapter = root / "target/ci/fai-clif-adapter"
    tools, identity = tool_identity(candidate, adapter, sdk)
    check(tools == report["tools"] and report["identity"] == identity and
          report["reference"] == json.loads(subprocess.check_output([reference, "build-info"])),
          "service observations belong to another compiler or SDK")
    native = report["compiler"]["native"]
    batches = {name: {"instructions": item["hash"]} for name, item in native.items()}
    paths = services.compiler_files(root)
    check(report["compiler"]["sources"] == {str(p.relative_to(root)): compiler.file_digest(p)
                                             for p in paths}, "compiler sources changed")
    configured = services.Tools(candidate, adapter, sdk, identity, settings["linker"]["path"],
                                tuple(metadata["nativeFlags"]))
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        folder = Path(tmp)
        snapshot = folder / "core.json"
        with snapshot.open("wb") as stream:
            subprocess.run([candidate, "program", "snapshot", "default", sdk, *paths],
                           stdout=stream, check=True, timeout=600)
        core = rebuild.snapshot(snapshot, batches)
        print(f"Verified {len(batches):,} instruction digests, IR SHA-256 {core['sha256']}", flush=True)
        for name, (expected, control) in verify.CASES.items():
            path = root / "bootstrap/fixtures/qualification" / f"{name}.fai"
            verify.seed_run(reference, path, expected)
            normal = verify.native(configured, folder / name, path, expected)
            disabled = verify.native(configured, folder / (name + "-control"), path, expected, control)
            verify.controls(name, normal, disabled)
            print(f"{name}: {normal['counters']['allocations']:,} allocations; "
                  f"{control}: {disabled['counters']['allocations']:,}")


if __name__ == "__main__":
    verify_services(bootstrap.OUT / "stage1/fai-boot", Path(sys.argv[1]).resolve(strict=True))
