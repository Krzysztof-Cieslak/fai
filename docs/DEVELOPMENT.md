# Development workflows

For compiler, tooling, runtime and standard library changes, add an entry
under `[Unreleased]` in [CHANGELOG.md](../CHANGELOG.md). The
[release guide](RELEASING.md#development-and-preparation) explains the
categories and how to defer individual entries.

Source-package releases use the manual workflow described in
[RELEASING_PACKAGES.md](RELEASING_PACKAGES.md). Each package owns a README and
`changelog.md`; prepare version changes in a PR, then qualify the merged source
with an exact published compiler. `python3 scripts/package_release.py check`
checks release metadata without building or publishing anything.
Private example/test projects declare `publish = false`, retain their workspace
checks, and do not need release changelogs. For LLM replay, persistence, and local
provider scenarios run `fai test -C packages llm-examples`; pure library contracts
remain under `fai test -C packages llm`.

Terminal library contracts are ordinary Fai tests: `fai test -C packages tui`.
Headless lifecycle checks run with `fai run -C packages
tui/examples/RuntimeChecks.fai`; the form, SQLite browser and simulated agent
examples require a real terminal. CI additionally runs Unix PTY fixtures for
keyboard input, resize and restoration. `packages/ci/actions/tui` runs with the
package workspace's pinned Fai release when the TUI package is selected.

PostgreSQL source-package integration uses the ordinary Fai CLI against a
disposable database. See `packages/postgres/README.md` for `FAI_PG_URL`, optional
TLS roots, and the JIT/AOT commands. `packages/ci/actions/postgres` provisions the CI
service and executes the Fai examples directly whenever dependency-aware
selection includes `postgres`; pure contracts still run through `fai test`.

## Daily package development

Use an installed Fai release. Package CI pins **0.3.0-alpha** in
[`packages/ci/compiler.json`](../packages/ci/compiler.json). Its version can
advance independently of the bootstrap compiler. To use those exact bytes,
choose a new installation directory, use Python 3.12 and run:

```sh
python3 packages/ci/install.py /path/to/new/installation
export PATH="/path/to/new/installation/bin:$PATH"
fai resolve --locked -C packages
fai test -C packages --package json
```

PowerShell, inside the MSVC developer environment:

```powershell
$compiler = python packages/ci/install.py "$HOME\tools\fai-packages"
$env:Path = "$(Split-Path $compiler);$env:Path"
```

The installer checks the versioned release manifest against its pinned SHA-256,
then checks the host archive, executable and `build-info`. The optional
`--cache DIR` retains downloads for that release. No Rust tools, compiler source,
bootstrap installation or global default change are needed. AOT programs still
use the system linker and SDK. See [the package guide](../packages/README.md)
for operating directly from the package workspace.

Diff's native contracts run with `fai test -C packages --package diff`; its
nested `diff-examples` package owns CLI/TUI dependencies and JIT/AOT integration
fixtures. Run `python3 packages/ci/integrations.py diff-examples --no-dependents`
with the installed compiler to check exhaustive small inputs, large sparse
edits, Git interoperability, CLI output and a non-interactive viewer snapshot.

Unicode's checked-in tables and complete conformance inputs come from
`packages/unicode/tools/generate.py`, using the SHA-256 pins in its `data.json`.
Run that tool with `--download` to populate its ignored cache and with `--check`
to verify reproducibility. `fai test -C packages --package unicode` checks native
contracts; the package integration runner exercises every pinned Unicode row in
both JIT and AOT without requiring a compiler rebuild.

Compression bridge changes require rebuilding the compiler/runtime. Then run
`fai test -C packages compression` and the package-local JIT/AOT integration with
`python3 packages/ci/integrations.py compression --no-dependents --fai /path/to/fai`.
The native compression tests exercise an independent zlib-rs backend and bounded
snapshot storage; run them alongside the Perceus space/storage targets.

Decimal contracts run with `fai test -C packages --package decimal` and
`--package decimal-codecs`. Their package-local JIT/AOT integrations cover large
coefficients, exact and rounded arithmetic, Float conversion, shared task use,
and exact JSON/YAML/SQL adapters. Neither package requires a compiler rebuild.

YAML contracts run with `fai test -C packages --package yaml`. Its `ci.json` pins
the published upstream data release and runs all 402 syntax/event cases, graph
rendering round trips and application-value checks under JIT and AOT. The separate
runtime fixture exercises large scalars, nested values and bounded alias expansion.
Use `python3 packages/ci/integrations.py yaml --no-dependents --fai /path/to/fai`.

Semver contracts run with `fai test -C packages --package semver`. Its package-local
integration programs cover large decimal components, long identifier/requirement
lists and stable version selection through JIT and AOT. Run them with
`python3 packages/ci/integrations.py semver --no-dependents --fai /path/to/fai`.

Glob contracts run with `fai test -C packages --package glob`. The nested
`glob-examples` package declares native traversal and Git-oracle fixtures in its
`ci.json`; run them with `python3 packages/ci/integrations.py glob-examples
--no-dependents --fai /path/to/fai`. The Git fixture uses installed Git with
isolated configuration and compares both explicit case policies.

Encoding contracts run with `fai test -C packages --package encoding`. Its package-local
`RuntimeChecks` integration covers all RFC 4648 codecs on large buffers and long
fixed-chunk streams through JIT and AOT. Run it with
`python3 packages/ci/integrations.py encoding --no-dependents --fai /path/to/fai`.
Dependency-aware checks include its PostgreSQL, LLM and TUI consumers.

UUID contracts run with `fai test -C packages uuid`. Its `ci.json` declares a
native fixture for injected and OS-backed entropy/clock generation. Run
`python3 packages/ci/integrations.py uuid --fai /path/to/fai` to exercise
that fixture and selected dependents, including SQLite UUID interoperability,
through JIT and AOT.

CSV contracts run with `fai test -C packages csv`. Its Fai `RuntimeChecks`,
`StreamChecks` and `StressChecks` examples exercise scoped files, mixed effects,
early stop, writer progress and bounded streaming through JIT and AOT. The CSV
example package declares those programs in `csv/examples/ci.json`; the generic integration runner
executes them on each platform using the pinned release.

Configuration development uses native Fai contracts in `packages/toml`,
`packages/dotenv`, and `packages/config`, with the same installed compiler. The Fai
`config/examples/RuntimeChecks.fai` fixture exercises scoped temporary files,
environment values and CLI overrides. `toml/examples/Conformance.fai` checks the
pinned upstream corpus and normalized-output round trips. Their respective
`ci.json` files declare the programs, inputs and pinned corpus. CI runs both JIT
and AOT using the same generic runner.

Regex contracts and named scenarios run with `fai test -C packages regex`, including
shared programs, immutable cursors, binary data and callbacks.
`packages/ci/fixtures/regex_toolchain.py --fai /path/to/fai` retains relocated AOT and
compile-negative effect/type checks. Native
engine changes additionally run the runtime regex tests and space/storage guards.

Logging contracts and named scenarios run with `fai test -C packages logging`:
direct and queued logging, complete file records, scoped capture, cancellation
and backpressure. `packages/ci/fixtures/logging_toolchain.py --fai /path/to/fai`
retains AOT, console-wire and effect-negative checks. `packages/ci/run.py` runs
them when logging or a dependency is selected.

The LLM library runs pure contracts with `fai test -C packages llm`; its private
example project runs replay, local-provider scenarios, and SQLite persistence
with `fai test -C packages llm-examples`.
`packages/ci/fixtures/llm_toolchain.py --fai /path/to/fai` retains AOT,
effect-negative compiler fixtures and Unix terminal integration. Live provider
smoke tests are opt-in through the Generate example and explicit environment keys.

Process package contracts run directly with `fai test -C packages process`.
`packages/ci/fixtures/process_toolchain.py --fai /path/to/fai` supplies the independent
Python child program to named binary-pipe, full-duplex, cancellation and pipeline
tests. It retains AOT, inherited-stdin, callback-effect and terminal checks.
`packages/ci/run.py` selects these checks for process changes. The interactive task runner is
`fai run -C packages process/examples/TaskRunner.fai -- git status --short`.

Use the compiler directly. Keep pure `example`/`forall` declarations beside
library implementations as executable documentation. Dedicated test sources
define explicitly typed private `tests : Test.Suite Test.Context { ... }` roots,
using `Test.test` for cases and `Test.property` with explicit `Arbitrary` values
for laws. Properties use the runner's seed/count/size settings and shrink failing
checks; generators and predicates are not evaluated during discovery. Named
cases get the same console, JSON and JUnit reporting as inline contracts:

```sh
fai check -C packages --package json
fai test -C packages --package json
fai test -C packages --package web
fai test -C packages --package logging --match 'logging backpressure' --junit target/logging.xml
fai test -C packages --package llm --list
fai test -C packages --package sql
fai test -C packages --package sqlite
fai test -C packages json/test/CodecSpec.fai --match treeRoundTrip
fai fmt -C packages --package json
```

The `packages/fai.toml` workspace declares its members and explicit local
replacements of their portable Git dependencies. Each selected package retains
a warm database for its library and dependencies. Omit `--no-daemon` for the local loop.
`fai check --no-examples` gives type-only feedback; normal `check` also evaluates
closed examples. `fai test -C packages` tests all source packages.

JSON example values and web loopbacks are checked by their named suites; the
Python harnesses retain JIT/AOT output comparisons and the independent JSON oracle.
`scripts/tests/filesystem_toolchain.py` runs the filesystem fixture's named cases
and retains the independent native-filename probe and relocated JIT/AOT checks.
Filesystem and process interoperability reports are written below
`$RUNNER_TEMP/fai-junit` in CI. Their temporary projects supply environment/OS
inputs without introducing implicit requirements into ordinary package tests.

Each package's `fai.toml` supplies its name, source ownership, dependencies, and
executable entries to both the compiler and repository CI. Normal and development
edges participate in CI impact selection; only normal edges determine dependency
cycles. Shared example modules live in nested example packages, allowing test
helpers to depend on their library without adding a production dependency back
to those helpers. Optional `ci.json` files declare integration programs and pinned
fixtures, using the manifest's identity and dependencies.

Keep the daemon warm for edit/check/test loops. Named cases still use fresh
workers; measure preparation separately from execution, and keep property trials
inside one named case rather than creating a worker for each generated input.

## Package-local integration programs

Add ordinary Fai integration programs to the owning package's `ci.json` rather
than adding a package-specific GitHub action or editing the shared workflow:

This file contains integration settings only. Its package name and dependency
edges come from the adjacent `fai.toml`.

```json
{
  "schemaVersion": 1,
  "integrations": [
    {
      "name": "runtime",
      "entry": "examples/RuntimeChecks.fai",
      "args": ["--port", "8100"],
      "env": {"EXAMPLE_PORT": "7100"},
      "stdoutLines": ["Example runtime checks passed"]
    }
  ]
}
```

`entry` is a forward-slash `.fai` path relative to that package, and must stay
inside it. Each integration name is unique within the package. The runner uses
the existing compiler to execute JIT, build AOT, and execute the native binary,
with identical application arguments and environment overrides. Commands use
argument arrays, never shell evaluation. Both executions use the shared
`packages/` directory as their working directory; compiler requests select the
entrypoint's owning manifest, including nested example packages. Temporary
native executables are removed when the run ends, including after failures.

All programs must exit successfully. Optional `stdoutLines` require complete
lines in stdout; optional `stdout` instead requires an exact UTF-8 output match.
They are mutually exclusive. `stdoutLines` accepts either LF or CRLF line
endings; `stdout` compares the exact bytes, including line endings. No expectation
means only the exit status is checked. Assertions and result markers remain in
the Fai programs themselves.

Optional fields:

| Field | Default | Meaning |
|---|---|---|
| `args` | `[]` | Application arguments, after `--` for JIT |
| `env` | `{}` | Per-program overrides of the inherited environment |
| `modes` | `["jit", "aot"]` | Nonempty, distinct execution modes |
| `platforms` | `["linux", "macos", "windows"]` | Nonempty, distinct supported hosts |
| `timeoutSeconds` | `180` | Positive timeout for each execution/build command |

Arguments and environment values support `${package}`, `${workspace}`, `${temp}`
and `${fixture:name}` path substitutions. Substitutions are performed once and do
not expand shell expressions or environment variables. Environment names must
be distinct ignoring case, matching Windows behavior. Unknown metadata fields,
duplicate JSON keys, invalid paths/options and unknown substitutions fail catalog
validation before execution.

A package can declare read-only external data repositories under `fixtures`:

```json
"fixtures": [
  {
    "name": "toml-test",
    "repository": "https://github.com/toml-lang/toml-test.git",
    "revision": "ff49d109861c1ad25af53f687f2aef19ab650600"
  }
]
```

Use `"args": ["${fixture:toml-test}/tests"]` to pass its path. Repositories use
HTTPS and a full pinned commit hash, verified after checkout. Only fixtures used
by selected programs are fetched, once per package/run. They live outside the
source checkout and are removed with the other temporary outputs. Checkout sets
`core.autocrlf=false`; repository attributes still apply. See `packages/toml/ci.json`
for a complete example.

Run the same integrations locally:

```sh
python3 packages/ci/integrations.py csv --fai /path/to/fai
python3 packages/ci/integrations.py toml --list
python3 packages/ci/integrations.py config --no-dependents --fai /path/to/fai
```

Local selection includes transitive dependents unless `--no-dependents` is used.
CI passes the already selected names with `--no-dependents`. Packages without
integration entries need no extra action.

Changes confined to integration metadata select the owning package's integrations,
without rerunning its contracts or its consumers. Package-local Fai tests and
executable entrypoints select that package's checks and integrations; library
source edits also select affected consumers. Package documentation alone needs
no compiler. Changes to the shared package runner, classifier, compiler pin
or workflow select all workspace members. Adding another ordinary Fai integration
therefore requires no workflow edit.

## Building the self-hosted compiler

Use Python 3.11.4+, the pinned native Rust toolchain and the system
[linker and SDK](INSTALLATION.md#building-native-programs). On Windows,
run inside the native MSVC developer environment. From a fresh checkout:

```sh
python3 scripts/compiler.py fetch-producer
python3 scripts/compiler.py check-graph
export FAI_BUILD_PROFILE=ci
export FAI_BOOTSTRAP_TEST_CLIENT="$(python3 scripts/compiler.py ensure --profile ci)"
export PATH="$(dirname "$FAI_BOOTSTRAP_TEST_CLIENT"):$PATH"
fai build-info
fai --no-local --frozen -C compiler test --match "identify the compiler" tests/CompilerCommandTests.fai
```

The producer is the published **Fai 0.3.0-alpha** installation for the host.
`fetch-producer` checks the pinned [release manifest](../bootstrap/producer.json),
archive size and SHA-256, client, Fai compiler, Cranelift adapter and every
SDK file. It checks `build-info` before placing the installation in the cache.
This leaves the global default and installed toolchains untouched.

To reuse a downloaded release, set `FAI_BOOTSTRAP_COMPILER` to the absolute
path of its `bin/fai` (`bin/fai.exe` on Windows). Keep `candidate.json`,
`libexec/` and `sdk/` alongside `bin/`. A launcher, a standalone executable
or a locally rebuilt kit will fail verification. `fetch-producer --offline`
verifies the selected or cached installation without a download.

Cargo builds the runtime archive and the low-level Cranelift adapter. The
published compiler uses its own SDK to build `compiler/src`. That executable
compiles the Fai SDK exporter against the freshly built archive and uses
the resulting SDK to compile the compiler again. The second generation
builds `compiler/host/client`. `ensure` installs both Fai programs, the
adapter and the SDK. A bare Cargo build produces only the native components.
`check-graph` requires exactly `fai-runtime` and `fai-clif-adapter` in the
Cargo workspace and its default selection. It resolves optional, build and
test dependencies and checks local package identities, target source paths
and declared features against
[`self_hosted.py`](../scripts/self_hosted.py). Review this inventory when
introducing a new native library or feature. Keep the `allocation-stats` feature
for the [measurement SDK](BENCHMARK.md#allocation-evidence).

The [compiler archive](https://github.com/Krzysztof-Cieslak/fai-old) contains the earlier compiler,
its release tags, developer workflows and comparison tools. Working on the
current compiler requires only this checkout and its pinned producer.

When editing `std/`, update each affected SHA-256 in
`compiler/src/resolution/Library.fai` after formatting the source. Check
the catalogue with `python3 -m unittest discover -s scripts/tests -p
'test_bootstrap_library.py'`. The SDK files and this trusted inventory must
agree before the Fai compiler can read private primitives or run library
contracts. A new module also needs a catalogue entry.

Run `python3 scripts/compiler_tests.py` with the environment above for the
named compiler tests, native ownership suite, authenticated library contracts,
language samples and incremental workspace checks. Linux x86-64 also supports
`--controls` to measure individual optimizations. For host changes, rebuild
the installation and run the affected suites:

```sh
python3 scripts/host_tools.py client --fai "$FAI_BOOTSTRAP_TEST_CLIENT" --test
python3 scripts/host_tools.py client --fai "$FAI_BOOTSTRAP_TEST_CLIENT" --integration
python3 scripts/host_tools.py installer --fai "$FAI_BOOTSTRAP_TEST_CLIENT" --test
python3 scripts/host_tools.py sdk --fai "$FAI_BOOTSTRAP_TEST_CLIENT" --test
python3 scripts/benchmark.py --fai "$FAI_BOOTSTRAP_TEST_CLIENT" --test
python3 scripts/benchmark.py --fai "$FAI_BOOTSTRAP_TEST_CLIENT" --integration  # Linux
```

Each `--test` and `--integration` command checks formatting in its temporary
project before running the suite. This includes the generated build metadata
and benchmark asset modules. A formatting error names the staged file; edit
the corresponding source or generator in the checkout.

The [installed tools](../compiler/README.md#installed-tools) are compiled
with the compiler. Test the command grammar and dispatch decisions with
`fai --no-local --frozen -C compiler test tests/ToolCommandTests.fai`.
The client and its command tests require a matching installation
even for `--help`. Tooling dependencies are pinned under `compiler/` so
compiler development remains independent of the `packages/` workspace.
`ToolDiagnosticTests.fai` checks workspace reports and diagnostic locations.
`ToolTestReportTests.fai` covers live lines, summaries, JSON and JUnit rendering.
`python3 scripts/tests/client_daemon.py --fai "$FAI_BOOTSTRAP_TEST_CLIENT"`
checks live traffic and interrupted submissions. `client_native.py` uses
the same option to exercise C libraries, argv, project outputs and JUnit.

For package-manager changes, `ToolRootTests.fai` and `ToolLayoutTests.fai`
exercise membership and source ownership. `ToolPackageCommandTests.fai`
drives package commands with a pure provider, including interrupted
previews, target selection and vendoring. `ToolPolicyTests.fai`,
`ToolPackageTests.fai` and `ToolPublicationTests.fai` cover target selection,
resolution and publication decisions. With the installed client configured,
`python3 scripts/tests/client_packages.py --fai "$FAI_BOOTSTRAP_TEST_CLIENT"`
checks the installed boundary. `client_publish.py` uses the same option
to test atomic publication and recovery with disposable Git repositories.

For language server changes, run `fai --no-local --frozen -C compiler test
tests/ToolEditorTests.fai`. `ToolSnapshotTests.fai` compares incremental
inspections against fresh workspaces, including dependency and alias changes.
With a rebuilt installation, run
`python3 scripts/tests/client_editor.py --fai "$FAI_BOOTSTRAP_TEST_CLIENT"`
for interleaved protocol sessions and restoration of package-backed projects.
The [installed Fai tests](../compiler/integration/) cover full editor replies
in both position encodings.

Once a kit is available, compiler development needs no Rust tools. Use
`python3 scripts/bootstrap_dev.py --kit "$(dirname "$(dirname "$FAI_BOOTSTRAP_TEST_CLIENT")")" -- run samples/Hello.fai`
to build edited compiler sources and run a sample without replacing the
working installation. See [the compiler development guide](../bootstrap/README.md).

Use the same installed compiler, workspace and `--no-local` setting when
alternating between an executable build and a focused test:

```sh
fai --no-local --frozen -C compiler build --bin fai-boot
fai --no-local --frozen -C compiler test tests/LexTests.fai --match "empty input"
```

The first request for each source set warms its queries. Subsequent requests
reuse that work and apply edits made while the other set was active. A new
test file joins the existing test scope. Supplying its path limits discovery;
`--match` alone still discovers the selected package's suites. The daemon
retains compiler work across requests, and each selected case still runs in
a fresh test worker.

### Diagnostic catalogue

Edit [the catalogue](ERROR_CODES.md) together with the code that emits a
diagnostic. Keep `### FAInnnn — title` headings in numerical order, followed
by the severity and explanation. The client embeds these headings and rejects
an unknown diagnostic. Keep retired codes reserved. `scripts/host_tools.py`
generates the client's code list directly from the catalogue.

```sh
python3 -B -m unittest discover -s scripts/tests -p test_self_hosted.py
```

## Cached compiler development builds

Public compiler distribution uses the native launcher and optimized `release`
archives described in [INSTALLATION.md](INSTALLATION.md) and
[RELEASING.md](RELEASING.md). The content-addressed development bundles below
retain their assertion-enabled profile and are not public release artifacts.

`scripts/compiler.py` manages an immutable, content-addressed compiler cache.
It requires Python 3.11+. A cache hit needs no Rust toolchain:

```sh
python3 scripts/compiler.py ensure --profile ci
python3 scripts/compiler.py ensure --profile ci --offline --no-build
python3 scripts/compiler.py key --profile ci
```

The default cache is `$XDG_CACHE_HOME/fai/compilers` (falling back to
`~/.cache/fai/compilers`), or `%LOCALAPPDATA%/fai/compilers` on Windows.
`FAI_COMPILER_CACHE` and `--cache-dir` override it. `ensure` prints the compiler
path on stdout; progress goes to stderr. It first checks the local exact-key
bundle, then looks for a matching successful GitHub CI artifact with `gh`, then
uses the verified 0.3.0-alpha producer and builds the current native components
if necessary. `--offline` skips remote bundle lookup; `--no-build`
reports a missing bundle instead of invoking Cargo.

Compiler CI prepares one optimized, assertion-enabled `ci` installation for
each host. Release verification builds from source even when the same compiler
is available in the cache. Package CI has its own pinned release.

`python3 scripts/compiler.py ensure --profile ci --cache-native` enables the
same native tool cache locally. The cache contains the Cranelift adapter
and Cargo's raw runtime archive, library search inputs and native flags.
The SDK exporter and client always use the selected Fai sources and the
current standard library. `key --profile ci` reports these
locations and identities:

| Cache | Identity | Reuse |
|---|---|---|
| `producers/<producerKey>` | Published installation ID from the pinned release | Save immediately after verification; verify again after every restore |
| `native/<nativeKey>` | Native sources, build settings, target, host compatibility and profile | Fai edits reuse the checked archive and adapter |
| `<key>` | Complete compiler inputs, including Fai sources and project metadata | Skip the bootstrap builds on an exact hit |

An edit to `compiler/src` still builds two generations on a compiler cache
miss. For quick trials with a working installation, use `bootstrap_dev.py`.
Changing the runtime, adapter or toolchain pin invalidates native reuse.
Standard-library edits invalidate the SDK and the complete kit. CI checks
the native dependency boundary on each full build.

`--profile package-dev` retains the more highly optimized local-development
profile and remains the script's default for compatibility. Both profiles keep
assertions and runtime leak checks, but have distinct cache keys and provenance;
an archive from one cannot be restored as the other. Use the same explicit profile
with `key`, `ensure`, `pack`, and `restore`. The cache key covers the files in `compiler/src`,
the compiler project metadata, the pinned producer, the native inputs in `scripts/compiler-inputs.json`,
the native target and host compatibility, build environment and bundle schema.
It is independent of branch names, commits, timestamps and checkout paths.
Package sources and documentation under `packages/`, and the Python presentation
under `scripts/performance_report/`, are outside those inputs. New compiler files,
Cargo configuration, dependency changes and embedded `std/`
sources invalidate the key. The compiler reports its source digest and complete
executable identity through `fai build-info`.

Bundles are checksum-verified ZIPs containing the installation and a cache manifest:

```sh
python3 scripts/compiler.py pack --profile ci --output compiler.zip
python3 scripts/compiler.py restore --profile ci --archive compiler.zip
```

Copy the complete directory containing `bin/`, `libexec/`, `candidate.json`
and `sdk/`. The SDK includes standard sources, the runtime archive and non-system
native import libraries. AOT needs the platform C linker/SDK; Windows
requires the MSVC developer environment. It does not need the producer's Cargo
registry or build directories. Remote reuse accepts successful default-branch
builds and same-repository ancestral PR builds, supporting native PR stacks;
push workflows only consume default-branch producers. Identity and checksums
are checked before an archive becomes a local cache entry.

Daemons are keyed by the full executable build identity as well as the workspace
and version. Switching compiler builds cannot silently retain an old warm
database. The Fai installation uses the same identity for native cache isolation;
individual objects are keyed by their instruction batches within that installation.

## Tooling checks

Use `fai test` for Fai sources, including the compiler's own named suites.
The Python tests below exercise build and CI scripts, installation checks,
and the independent checks on compiler output. For example, a successful test
report must account for every declared case in `compiler/tests`.

Filesystem changes also run `scripts/tests/filesystem_toolchain.py --fai
/path/to/fai`: a relocated-compiler JIT/AOT fixture covering native paths,
temporary scopes, cancellation, metadata/links, and atomic replacement. API and
migration details are in [FILESYSTEM.md](FILESYSTEM.md).

```sh
python3 -m unittest discover -s scripts/tests -v
python3 scripts/tests/smoke_compiler.py --fai /path/to/fai
```

The smoke test relocates the installation, gives it empty Rust homes, checks warm
daemon reuse, and runs contracts, JIT and AOT. `--other-fai /path/to/another/build`
also verifies that two builds with the same package version use different daemons.
The package workflow runs `packages/ci/fixtures/json_toolchain.py` and
`packages/ci/fixtures/web_toolchain.py` for the respective packages. Pass
`--fai /path/to/fai` to exercise a different installed compiler locally.

## CI selection and compiler reuse

Rust test jobs use Cargo's `ci` profile (`--cargo-profile ci` for nextest):
optimization level 1 and no debug symbols, with debug assertions and
overflow checks explicitly enabled. Runtime counters and native leak guards
remain enabled. The nextest `unit` and optional `proptest` filters partition
the complete native workspace. Doctests and test-partition validation use
the same Cargo profile. The task-migration regression still runs
separately with `--release` to check the fully optimized runtime.

Compiler jobs exclude `packages/` from their checkout. The platform matrix
activates the verified CLI on PATH and exports
`FAI_BOOTSTRAP_TEST_CLIENT` for native host tests. `scripts/ci_tests.py` runs
four independent groups on each runner and reports elapsed time per group.

| Group | Work |
|---|---|
| Native | nextest, Linux test inventory checks, launcher and relocation |
| Compiler | The complete named compiler suite with source-site checks |
| Execution | Ownership, standard library, samples, incremental checks and Linux optimization controls |
| Integrations | Filesystem, release archive, relocated compiler fixtures, optimized task migration and Linux doctests |

Commands within each group run in order. A failure stops its group and fails
the job. Other groups finish and keep their reports. Separate Fai runtime
directories isolate the groups' daemon state. The verified compiler builds the
launcher in `compiler/host/installer`. Run its named tests and compile it with
`python3 scripts/host_tools.py installer --fai "$FAI_BOOTSTRAP_TEST_CLIENT"
--test --out target/fai-installer`. The
release-mode runtime regression uses its own profile while native tests run.
`scripts/compiler_tests.py` runs both Fai groups by default. For targeted runs
use `--group compiler` or `--group execution` (add `--controls` on Linux x64).

On a miss, `cargo nextest archive` builds the native tests and their companion
executables. The platform job always runs `cargo nextest run` against this
archive with the current compiler. CI keys the archive on the native compiler
inputs, Rust test sources, embedded fixtures, test policy, host, tool versions
and absolute build paths. Changes under `compiler/src/` can reuse those Rust
executables. The archive contains no results. Compiler release verification
always builds fresh archives.

Cross-platform Rust builds derive Cargo package and target selectors from the
existing `cross-os` filter in `.config/nextest.toml` and `cargo metadata`.
Selected packages retain their test targets; named integration binaries select
their owning packages. Native properties are identified by their module paths.
Cargo's target-name selectors are shared across selected packages, so same-named
targets and required support binaries may still build, but the unchanged nextest
filter decides which tests run. Unknown selector syntax or missing targets fails
closed rather than silently dropping coverage.

`python scripts/cross_os.py plan` shows the derived Cargo arguments;
`python scripts/cross_os.py run` runs that scope with the existing `ci` Cargo and
`cross-os` nextest profiles. Linux builds the entire native workspace and runs
`python scripts/cross_os.py verify`: it lists tests under both the full build and
the narrowed selectors, comparing exact binary/test identities. In CI,
`--archives DIR` lists the independently built `unit.tar.zst` and `cross-os.tar.zst`
under the same cross-platform policy. The partition check also reruns on the
full archive. These checks run on every native test job on Linux, including hits.
Any missing or additional selected test fails the required Linux job. Platform
jobs continue to compile and execute their own platform-specific test cases.

Required Rust jobs and cold native builds share `.github/actions/rust-cache`.
Its `fai-rust-v1` namespace does not restore the historical empty dependency
entries. Only jobs that actually run Rust invoke the action; its normal success
hook saves dependency artifacts. Compiler bundle hits still need no Rust cache.
Job summaries report compiled rlib/rmeta counts and bytes after restoration and
building, distinct from the cache service's key-hit status. An empty exact hit
warns rather than blocking Cargo's normal rebuild. Dependency artifacts remain
disposable acceleration, never evidence that tests passed.

The repository workflow compares each PR with its immediate base and each
push with the previous commit. [Stack tips and full reruns](#ci-for-stacked-pull-requests)
also cover the cumulative changes since `main`. The workflow routes
`packages/**` and `.github/workflows/packages.yml` to a separate
[reusable workflow](../.github/workflows/packages.yml). This lets both
matrices run independently on a mixed PR while preserving the four required
checks. `fmt + clippy` requires successful lint and a successful package
workflow when selected. A missing selection or unexpected skip fails the gate.
Using the Git diff also covers paths beyond GitHub's event filter limit.
Compiler release verification forces the compiler checks only.

| Changes | Work performed |
|---|---|
| Package library source, e.g. `packages/json/src/**` | Package and affected consumers' formatting, type checks, contracts, and integrations |
| Package test source or executable entrypoint | Owning package's checks and integrations, not production consumers |
| Package-local `ci.json` integration metadata | Owning package's integrations, without contract checks or downstream tests |
| Package/root README, `AGENTS.md`, `llms.txt`/`llm.txt`, or Markdown/text under `docs/` except the embedded error catalogue | Lightweight change/catalog validation; no compiler or Rust build |
| `packages/fai.toml` or `packages/fai.lock` | Affected members, override consumers and changed lock-graph roots plus dependents; whole-workspace locked validation |
| `packages/ci/` or `.github/workflows/packages.yml` | All package checks and integrations on the pinned release |
| `scripts/performance_report/**` | Python syntax and two presentation fixtures; no Cargo or compiler bundle |
| `editors/vscode/**` only | TypeScript checks, grammar tests and VSIX packaging; no Rust or compiler bundle |
| Explicit Python-tooling files | Selected unit tests; release tooling also runs cached-compiler archive/relocation checks, without the Rust workspace suite |
| Compiler, runtime, `docs/ERROR_CODES.md`, embedded `std/`, compiler infrastructure or unknown paths | Fai compiler, full native host checks, compiler fixtures and VS Code checks |

Dependency impact uses both the base and head catalogs, so deleting or changing
an edge does not hide an affected dependent. Normal dependencies propagate library
changes transitively. A development dependency affects its consuming root's tests
and integrations, but does not invalidate that root's production consumers.
Renames include both old and new paths. Source ownership comes from each manifest's
`source-dir`, `test-dir`, executable entries and platform source roots. The deepest
matching root wins, with production retained on ties or uncertainty. Legacy
metadata and unrecognized package files retain conservative consumer checks.
New source-package directories must include `fai.toml`; malformed catalogs and
missing dependencies fail classification. An unavailable comparison base selects
the full lane conservatively.

Docs-only diffs retain the four required check names but do not restore a compiler
or run Cargo. Documentation mixed with code never suppresses the code's checks.
Integration-only diffs still prepare the compiler and validate all locked graphs.
The selector publishes separate integration/package-check lists; required jobs
reject missing or inconsistent lists instead of silently skipping checks.
Mixed package/presentation changes run both relevant lanes. Changes to the Rust
report-data exporter or CI infrastructure retain the full compiler checks.

VS Code changes use `.github/actions/vscode` once under the existing required
`fmt + clippy` check. It installs the committed npm lock with Node 24, runs
`npm run check-types`, `npm test`, and `npm run package`, then uploads
`fai-vscode-extension` containing the VSIX. Packaged extension documentation also
uses this lane. Root documentation-only changes still run neither Node nor Rust.
Mixed editor/package/reporting changes run all relevant checks without promoting
an otherwise isolated change to a Rust build. Full compiler checks include the
editor lane because grammar tests read the source samples. The manual Editors
workflow reuses the same action rather than keeping a separate check sequence.
For a VS Code-only, package-only or docs-only diff, the otherwise-idle compiler platform checks run on Ubuntu,
retaining their required names without waiting for native macOS/Windows capacity.
Mixed changes that need platform checks retain their usual native runners.

### CI for stacked pull requests

Every PR retains the four required checks. The CI summary and the
`Validate … coverage` step in each test job show which work ran:

| Coverage | When | What runs |
|---|---|---|
| `standard` | Standalone PR, sole remaining layer, full rerun into `main`, or uncertain position into `main` | The usual checks for the changed files on all applicable hosts |
| `bottom` | Confirmed lowest unmerged PR targeting `main` with another layer above it | Selected Linux and Windows checks for the compiler and packages. The protected macOS job validates the selection on Ubuntu. |
| `middle` | Confirmed intermediate PR in a native stack targeting `main` | Lint and the full selected Linux suites. The macOS and Windows jobs validate the selection on Ubuntu. The package matrix selects Linux only. |
| `cumulative` | Top PR, full rerun of a higher PR, or uncertain position above `main` | All applicable hosts for the union of the immediate diff and the diff from `main` |

A documentation-only tip therefore runs platform checks for compiler changes
below it. An edit that undoes a lower change still gets its own checks. Package
CI compares the two baselines independently, including their lock graphs and
dependencies, and combines the selected packages in dependency order. It keeps
the pinned release and its separate checkout. The changelog check always uses
the immediate diff. Pushes to `main` and release verification are unchanged.

GitHub supplies [stack metadata](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/optimizing-ci-for-stacked-pull-requests)
in the PR event. `gh stack submit` can open the PRs before linking them.
The selector confirms the head, base and position using a read-only API call
before deferring a platform. If the stack is absent on a newly opened PR
or a PR above another branch, it retries once after 15 seconds to allow
linking. Updates to standalone PRs avoid this delay. An unavailable API, stale
revision or non-linear history keeps platform coverage. The lowest unmerged
PR uses its direct `main` base, even if earlier layers have already merged.
Higher PRs use the stack base, falling back to the fetched `origin/main` when
GitHub omits the SHA.

**Before merging a stack or a prefix**, check all four required results on
every current PR head, then verify the highest PR you intend to merge:

```sh
python3 scripts/ci.py merge-point PR_NUMBER
```

If the selected PR has `bottom` or `middle` coverage, use the run ID printed
by the command. A rerun of **all jobs** requests all applicable platforms on
that revision: `standard` when targeting `main` directly, `cumulative` above
another layer. Retrying only failed jobs can reuse the earlier selection.

```sh
gh run rerun RUN_ID
gh run watch RUN_ID --exit-status
python3 scripts/ci.py merge-point PR_NUMBER
```

After successful verification, use `gh stack merge PR_NUMBER --yes --rebase`
and `gh stack sync`. Recheck if the group or any head changes. GitHub's merge
button checks the four required results without distinguishing deferred
platform checks. The verifier is a separate read-only check.

### Python tooling

Python-tooling selection is an exact file allowlist in `scripts/ci_tooling.py`,
not a blanket `scripts/` exemption:

| Group | Files and checks |
|---|---|
| `release` | `scripts/release.py`, the two `scripts/install/install.*` templates, their unit tests and the PowerShell archive harness; release/installer unit tests and native archive/relocation smoke checks |
| `performance` | `scripts/performance.py`, `scripts/performance_publish.py`, and `scripts/tests/test_performance.py`; publication/orchestration unit tests plus existing presentation fixtures |
| `junit` | `scripts/junit-summary.py` and `scripts/tests/test_junit_summary.py`; valid, missing and malformed JUnit fixtures |

The release lane checks both Windows PowerShell and PowerShell 7 on Windows and
shell syntax on Unix. Its native fixture uses the existing `ci` compiler: release
archive creation preserves its exact bytes and original build metadata, then the
relocated compiler runs contracts, JIT, AOT and daemon checks with empty Rust
homes. It never relabels a CI binary as an official release. Actual publication
still requires the complete release qualification workflow. On a compiler-cache
miss, only the usual CLI bootstrap may build; no Rust workspace test suite is
selected by these tooling edits.

Missing test files, unknown groups and inconsistent selector outputs fail closed.
Compiler/bootstrap scripts, the shared tooling runner, source-selection code,
release target definitions and other unknown paths keep full validation. Mixed
tooling/package/editor/presentation changes retain every relevant check. Run a
tooling group locally with `python scripts/ci_tooling.py --groups '["junit"]'`.

### Package CI

The package jobs check out only `packages/`. The selector, installer, fixture
actions, Python tests, integration runner and report checks all live under
`packages/ci/`. Run `python3 packages/ci/scope.py --base origin/main`
to review the affected projects, or `--all` for the full list.

Workspace metadata is compared structurally against the same base. Literal member
additions/removals select their packages. Changed in-tree overrides select the
replaced package and its consumers; member-scoped overrides select their named
roots. Each root/platform lock graph is compared together with all its referenced
source descriptors, so a shared or external dependency update selects every
affected root. Selection then includes base/head transitive dependents. Adding an
isolated package, its local override, and its platform graphs therefore tests only
that package, not its unchanged dependencies or unrelated libraries.

Member/record reordering, comments, and the lock's informational `resolved-with`
field do not select package tests. Global settings such as compiler pins or lock
targets, unscoped external overrides, nonliteral/unknown paths, unsupported
metadata and metadata creation/removal conservatively select all packages.
Malformed compared structures fail selection. Compiler-owned validation remains
authoritative even for metadata-only diffs with no selected tests. Selection
reasons appear in the workflow summary. Other files in the same PR do not
expand the package selection.

The pinned compiler runs `fai resolve --locked -C packages` before native package
operations. This validates all declared root/platform graphs, including non-host
targets, without updating the committed lock. Invalid manifests, missing/stale
graphs and malformed locks fail the job. Workspace validation runs even when the
package selection is empty; an orphan workspace lock requires its manifest.
Legacy directory trees with neither workspace file keep their existing checks.

Each host runs the selected contracts and integrations concurrently with separate
daemon directories. Package checks run in dependency order. The PostgreSQL and
terminal actions provision their own fixtures. To run a package's checks locally:

```sh
fai resolve --locked -C packages
fai fmt --check --locked -C packages --package PACKAGE
fai test --locked -C packages --package PACKAGE --seed 42 --count 128 --deny-focused --junit /absolute/path/PACKAGE.xml
fai check --no-examples --locked -C packages --package PACKAGE
```

Contract tests run before the separate check so compilation failures also reach
the JUnit report. CI writes per-package reports beneath the job's temporary
`fai-junit` directory, outside restored caches. `packages/ci/reports.py` checks
the counts against the reported cases and requires a report for each selected
package and applicable native service suite. Integration-only runs may have
no contracts. An `always()` upload preserves available XML on failures.

Package CI caches the versioned manifest and compressed release archive by
host and pin. Every restore verifies their bytes before extraction. A missing
release or invalid checksum fails the job. The compiler jobs alone publish
`compiler.zip` artifacts keyed by the checkout build fingerprint for later
compiler development, with 30-day retention.
