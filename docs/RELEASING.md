# Compiler release runbook

Compiler releases are explicit, manually dispatched operations. Source packages
under `packages/` retain their own [publishing workflow and tags](RELEASING_PACKAGES.md).

## Development and preparation

Record every compiler, runtime, tooling and embedded standard library change
under `[Unreleased]` in [CHANGELOG.md](../CHANGELOG.md), including internal
improvements. Source packages keep their own changelogs. CI checks the
headings and the actual PR diff, including deletions and renames.

Use the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) categories
`Added`, `Changed`, `Deprecated`, `Removed`, `Fixed` and `Security` as
level-three headings. Use each at most once per version and omit unused
categories. An optional `### Highlights` can introduce major changes and
upgrade steps. Include migration instructions for breaking changes.

Prepare on a feature branch. The examples use the 0.3.0 release; substitute
the requested version for a new release.

```sh
git fetch origin
git switch -c release/0.3.0 origin/main
python3 scripts/release.py prepare 0.3.0
```

`prepare` also accepts `major`, `minor`, or `patch` from a stable workspace version.
Prerelease transitions require an exact version. Preparation updates the workspace
version and internal Cargo.lock entries, moves release notes into a dated
version section and updates the comparison links. Changes are journaled under the
Git directory; after interruption rerun the same exact version. Conflicting user
edits are retained and reported.

To keep an entry out of a compiler release, mark its bullet under the
appropriate category in `[Unreleased]`:

```markdown
### Changed

- The compiler reuses cached queries across builds.
- **Deferred:** The experimental formatter preserves additional comments.
```

Preparation leaves the marked bullet and its indented details under `Changed`
in `[Unreleased]`. Remove `**Deferred:**` when the change is ready. For notes
using the former `Deferred` heading, move each bullet to its category and
mark it individually. Dated sections cannot contain deferred entries.
Source-package releases still require all Unreleased entries to be promoted.

Review and commit the edits, then validate:

```sh
python3 scripts/release.py validate --version 0.3.0
```

Validation requires a clean checkout, matching Cargo versions and lock records,
an exact nonempty dated changelog section, and no ordinary Unreleased entries.
Publish the preparation PR and require all protected checks before merging.
Compiler release verification is independent of the source packages. The
package workspace can adopt a new prerelease after publication by changing
its CI pin and explicitly admitting it in the relevant `fai-version` ranges.

To qualify a prepared commit without publishing, dispatch a **build-only**
run from a branch that contains the self-hosted release workflow:

```sh
gh workflow run release.yml --ref BRANCH -f version=0.3.0 -f source_ref=COMMIT -F build_only=true
```

This checks all six installations and compares their compiler semantics in
`verified-matrix`. It creates no tag or release and leaves the stable
download channel unchanged.

## Dispatch and monitor publication

Use a clean checkout of the exact merged release commit:

```sh
python3 scripts/release.py dispatch --version 0.3.0 --source-ref COMMIT
gh run watch RUN_ID --exit-status
```

The helper returns JSON containing the source commit, run ID, and run URL. A
unique request ID correlates the dispatch with its actual workflow, avoiding races
with other releases. If dispatch succeeds but run discovery times out, search for
that request ID before dispatching again.

The equivalent direct operation is:

```sh
gh workflow run release.yml --ref main -f version=0.3.0 -f source_ref=COMMIT
```

The Actions UI accepts the same `version` and `source_ref` inputs. The latter
defaults to main but is resolved once to a commit. Allowed source branches are
configured in `scripts/release-targets.json`; add protected maintenance branches
there deliberately. The workflow has no tag-push or release-event trigger.
The `publish` helper is workflow-only; local maintainers use `dispatch` so the
complete qualification dependency graph runs before any public release is made.

If publication fails after creating the annotated tag, keep the tag and tested
artifacts unchanged. After correcting the publication helper, use the manual
recovery workflow from `main`:

```sh
gh workflow run release-resume.yml --ref main -f version=0.0.1 -f run_id=SOURCE_RUN_ID
```

Recovery accepts only a completed manual Release run from a protected release
branch, with every native qualification and full-source check successful in that
same run. The existing tag must identify its commit. The corrected helper checks
out that original source separately, downloads its original artifacts, rechecks
the complete matrix and checksums, and publishes the draft. It never moves the
tag or substitutes a new compiler build. The original build attestations remain
attached to the exact artifact bytes. Runs dispatched against source different
from their workflow commit require a fresh complete qualification rather than
this recovery path.

To diagnose a candidate on one native host before merging, dispatch the workflow
from that branch with `build_only=true` and an optional `qualification_target`:

```sh
gh workflow run release.yml --ref BRANCH -f version=0.3.0 -f source_ref=COMMIT -F build_only=true -f qualification_target=aarch64-pc-windows-msvc
```

Build-only runs retain artifacts and execute native qualification; tag creation,
publication, and the full-source verification job are disabled. Actual publication
still requires a prepared, merged source commit and the complete six-host matrix.

## Qualification and artifacts

`scripts/release-targets.json` defines six required native targets: Linux/glibc,
macOS, and Windows/MSVC, each on x86-64 and ARM64. All must pass. Build baselines
are pinned runner families: Ubuntu 22.04/glibc 2.35, macOS 15, Windows Server 2022
for x64, and Windows 11 for ARM64. Changing a baseline is a documented support
policy change.

Publication forces full source verification on the selected commit. Native
jobs test the runtime and Cranelift adapter and run the launcher tests
before packaging. The pinned Rust toolchain builds the adapter and the
runtime archive. Fai builds the SDK exporter, client and launcher. Each host verifies
its complete published 0.3.0-alpha installation against `bootstrap/producer.json`
before building generation one. The `selfBuild.producer` field records that
installation's `toolBuildId`. Generation one builds the SDK exporter against
the archive and compiles generation two with the resulting SDK. Generation
two builds the client and generation three. Release
packaging requires identical instructions, objects, typed and owned IR,
and executable bytes for the last two builds. Each host installs the
resulting archive through a local GitHub-shaped download server.
Qualification covers checksums, installation,
selection, missing pins without downloads, contracts, JIT, AOT, daemon, LSP,
upgrade behavior, and corrupt-transfer recovery. Published previous stable
compilers are exercised alongside the candidate when available; first releases
also have native multi-version launcher fixtures.
Native build archives are retained before smoke tests to support diagnosis of a
failed qualification. Publishing still requires every qualification job to pass.

Advance the bootstrap compiler in a separate change after publication. Verify
the new release and its `release.json` with `gh release verify` and
`gh release verify-asset`. Copy those exact manifest bytes to
`bootstrap/producer.json` and update the version and SHA-256 in
`scripts/self_hosted.py`. Exercise all six hosts in a build-only run.
The stable download channel is independent of this pin.

For local native packaging:

```sh
python3 scripts/compiler.py fetch-producer
python3 scripts/release.py pack --target x86_64-unknown-linux-gnu --output dist
python3 scripts/tests/release_smoke.py --directory dist --target x86_64-unknown-linux-gnu --previous-stable
```

Launcher archives contain exactly `bin/fai` (or `bin/fai.exe`), `metadata.json`
and `LICENSE`. Compiler archives also contain `candidate.json`, the self-built
`libexec/fai-compiler`, `libexec/fai-clif-adapter` and `sdk/`. Windows programs
use the `.exe` suffix and the static MSVC CRT. `sdk/manifest.json` binds the
runtime archive, native libraries, ABI and standard sources by checksum. The
installer checks the exact member set and every component before activation.
Releases from 0.3.0-alpha require at least that installer. The new launcher
also accepts historical single-file compiler archives.
Any signing must precede hashing and qualification of the final binaries.

The publishing job assembles all target reports and checks that they identify
the same source commit and source digest. It publishes compiler and installer
archives plus `release.json`, `SHA256SUMS`, `install.sh`, and `install.ps1`.
`release.json` is the versioned machine-readable contract: canonical version/tag,
commit, installer compatibility, target requirements, archive sizes/hashes,
executable hashes, and compiler build information. Build provenance is attested.

## Publication, retry, and verification

Before first publication, enable GitHub **immutable releases** in repository
settings and protect `v*` tags against updates/deletion. The release job needs
contents write permission; build/test jobs have read-only repository permissions.

Repository administrators can enable and inspect the immutable-release setting:

```sh
gh api --method PUT repos/Krzysztof-Cieslak/fai/immutable-releases
gh api repos/Krzysztof-Cieslak/fai/immutable-releases
```

Publication verification requires GitHub to report the release as immutable.

After all verification succeeds, the workflow creates annotated `vVERSION` on
the tested commit, uploads a complete draft release, verifies uploaded digests,
and publishes. Notes are exactly the committed changelog version section.
Prereleases are opt-in. Stable Latest promotion is serialized and compares SemVer,
so publishing an older maintenance line does not replace a newer stable release.

```sh
python3 scripts/release.py verify --version 0.3.0
```

Verification checks source identity, asset completeness and digests, release
notes, and prerelease status. It reads the changelog from the tagged commit,
so later edits to the repository's release history do not affect verification.
Fetch the tag first if the commit is missing from a shallow checkout.
`--directory PATH` can use already-downloaded release files. Report the
release URL and commit with the workflow outcome.

A failed run leaves the existing stable release usable. Inspect logs and rerun
that workflow with the same commit/version. Draft assets can be replaced by a
new fully verified attempt; published assets cannot. An already-published matching
release is verified on retry. A conflicting tag is an error, never force-moved.

Correct a published defect with a new version. If needed, restore the stable
pointer explicitly:

```sh
gh release edit vKNOWN_GOOD --latest
```

Keep the original exact-version artifacts available and explain the correction
in the new release's changelog. Installed project pins remain exact.
