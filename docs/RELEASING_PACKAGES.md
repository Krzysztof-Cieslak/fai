# Releasing source packages

Source packages live in one repository but have independent versions, changelogs,
and path-scoped tags. The manual **Package release** workflow publishes prepared
versions with the existing `fai publish --plan` validator. It never edits source
files, creates a version-bump commit, pushes `main`, or force-moves a tag.

## Prepare a release

1. Update each selected package's `fai.toml` version, README, and `changelog.md` on
   a feature branch. Move its Unreleased entries into a nonempty, dated version
   section. The **0.1.1** libraries support **Fai 0.1.x and 0.2.x**. The
   **web 0.2.0** release requires **Fai 0.2.x** for `Url.queryValue`.
   The six nested example/test projects set `[package] publish = false`; they
   remain workspace members but have no independent releases or changelogs.
2. Preserve authored dependency ranges. Include any as-yet-unpublished dependency
   versions in the same batch, including published development dependencies.
   Public packages must not depend on private projects: put tests needing example
   helpers in the example project's test directory instead.
   Use `all` for validation of the full set of 27 libraries. For publication
   select batches of at most five libraries in dependency order to respect
   the repository's ref update limit. Each selected batch is atomic. Publish
   and verify its dependencies before dispatching the next batch.
3. Run `python3 scripts/package_release.py check` to check prepared package
   metadata. Run the affected native package tests and integrations as described
   in [DEVELOPMENT.md](DEVELOPMENT.md).
4. Merge the preparation PR through the normal required checks. Record its exact
   merged commit. The workflow only accepts commits already on `main`.
5. Publish the chosen compiler first using [RELEASING.md](RELEASING.md).
   The examples below use the published **0.2.0** compiler for those package versions.

Package requirements describe compatibility; `compiler_version` identifies the
one exact published compiler used for qualification. The workflow verifies its
immutable release, checksums, and build information. It never substitutes a
source-built compiler or silently downloads a newer version.

## Validate without publishing

Use GitHub CLI from an authenticated maintainer session. Replace `COMMIT` with the
full merged source commit:

```sh
gh workflow run package-release.yml --ref main \
  -f packages=all -f compiler_version=0.2.0 -f source_ref=COMMIT \
  -F publish=false
```

For an individual package or a future mixed-version batch:

```sh
gh workflow run package-release.yml --ref main \
  -f 'packages={"json":"0.1.1","sse":"0.1.1","web":"0.2.0"}' \
  -f compiler_version=0.2.0 -f source_ref=COMMIT -F publish=false
```

`all` selects the exact versions already written in every publishable manifest. It
does not calculate bumps. Explicit JSON selections must match committed versions;
unknown/duplicate names, private projects, and unprepared changelogs are rejected.

Inspect the resulting run in Actions or use `gh run list --workflow
package-release.yml`, then `gh run watch RUN_ID --exit-status`. Avoid confusing
another maintainer's run with your dispatch: check the source commit and inputs.

## Qualification

The workflow installs the exact published compiler on **Linux x86-64** and
runs `fai publish --plan` once for the selected commit and batch. The publisher
checks:

- Fresh external-consumer graphs, without development locks, local overrides,
  or vendor substitutions.
- Production libraries separately from each package's development/test graph.
- Named tests and inline contracts, with committed focus markers rejected.
- Executable preparation on Linux and dependency metadata for macOS ARM64 and
  Windows x86-64, as declared in `packages/fai.toml`.
- An advisory public API difference against previous releases, where available.

The plan records Linux in `validatedHost` and the other two platforms in
`metadataTargets`. Metadata checks resolve dependencies without executing
code on those platforms. The [package development workflow](../.github/workflows/packages.yml)
runs affected native tests and integrations on Linux, macOS and Windows using
[its own release pin](../packages/ci/compiler.json). The publication workflow
uses the exact `compiler_version` specified for qualification.
[Compiler releases](RELEASING.md) still qualify all six native targets.
Private example projects keep their workspace checks and integration programs
in CI and receive no package tags.

## Publish and verify

Dispatch the same request with `-F publish=true`. This reruns Linux qualification.
The final job requires exactly one Linux report from that run, checks the source
commit, tree, package versions and metadata targets, and independently verifies
the compiler build against the immutable release manifest before creating tags.

It creates annotated package tags and pushes the batch atomically. GitHub releases
use the package changelog as their notes and are explicitly **not Latest**, leaving
the compiler installer channel unchanged. Publication shares the compiler
release lock. Repository immutable releases must remain enabled; protect
`packages/**` tags against update and deletion as well.

```sh
gh release view packages/json/v0.1.1
git ls-remote origin refs/tags/packages/json/v0.1.1 'refs/tags/packages/json/v0.1.1^{}'
```

The `package-publication` artifact records each package URL and exact source
commit. Check it, then smoke-test a clean external application with the documented
`fai add` command. The normal consumer validation already checks package graphs,
but a real fresh installation remains useful end-user verification.

If publication is interrupted, rerun the **same source, compiler, and package
versions**. Matching annotated tags and immutable releases are retained; missing
release pages are completed. A conflicting tag or release is an error, never an
excuse to rewrite it. Atomic tag publication prevents a partially advertised
dependency batch, although GitHub release pages are necessarily created one at
a time. Correct a published defect with a new version and a new preparation PR.

For a run created under the earlier three-host policy, use `gh run rerun RUN_ID`
to retain its original workflow and evidence requirements. The Linux-only
workflow applies to source commits containing the updated publisher.
