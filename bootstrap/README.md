# Compiler development tools

The [implementation guide](../docs/BOOTSTRAPPING.md) defines what to verify.
The `compiler` package uses the standard library only. An existing
installation and native linker suffice for editing, building and testing it.
For a first build, see [the host prerequisites](../docs/DEVELOPMENT.md#building-the-self-hosted-compiler).
From the repository root:

```sh
python3 scripts/compiler.py fetch-producer
client=$(python3 scripts/compiler.py ensure --profile ci)
kit=$(dirname "$(dirname "$client")")
python3 scripts/compiler_tests.py --fai "$client"
```

`fetch-producer` verifies and caches the complete [Fai 0.3.0-alpha
installation](producer.json) for the host. It leaves the user's default
toolchain untouched. Use `fetch-producer --offline` to check a cached copy
or a complete release selected through `FAI_BOOTSTRAP_COMPILER`.

On Linux x86-64, add `--controls` to exercise the native instruction and
allocation checks. `scripts/qualify_compiler.py isolated` compares Linux
rebuilds with restricted filesystem access. `native --target TARGET` also
checks a relocated installation and recovery on a release host. Both
qualification commands require a clean commit and verified producer.

## Running one compiler test

For day-to-day edits, point `kit` at the directory containing `bin/` and `sdk/`.
Use the same installation and working directory across edits:

```sh
"$kit/bin/fai" --no-local --frozen -C compiler check --no-examples tests
"$kit/bin/fai" --no-local --frozen -C compiler test --seed 42 --count 128 \
  --match "addition uses the two raw parameters" tests/ScalarCodeTests.fai
```

Drop `--match` and its argument to run the whole file. The first request
loads the package. The daemon retains its dependency graph; each selected
case starts a fresh process and receives the current test arguments.
Large suites share the [verified machine code](PROTOCOL.md#repeated-named-cases).
These commands use the installed compiler to compile the edited sources as
the program under test. Rebuilding the installation is a separate operation.

For ownership changes, start with `tests/ReferenceCountTests.fai` for
generated call and branch checks. The [native Perceus tests](../compiler/perceus/README.md)
exercise the machine code and check allocation, storage and resource lifetimes
with one private compiler. Both paths work without Cargo, the Rust comparison
binaries or a series of compiler rebuilds.

## Trying the edited compiler

Use an extracted, trusted private kit for your host, Python 3.11.4+ and
the native linker. With the kit already available, these commands run
without a Rust toolchain or a Rust source checkout. From the repository root:

```sh
kit=/absolute/path/to/private-kit

# Check an implementation edit with the existing compiler and its warm daemon.
"$kit/bin/fai" --no-local --frozen -C compiler test --deny-focused \
  --match "addition uses the two raw parameters" tests/ScalarCodeTests.fai

# Build the edited compiler and use it on a real source file.
python3 -B scripts/bootstrap_dev.py --kit "$kit" -- run samples/Hello.fai

# Build and test the allocation workloads with the edited compiler.
python3 -B scripts/bootstrap_dev.py --kit "$kit" --perceus
```

The first command compiles the test and the Fai modules it exercises.
The other two use the installed compiler to build `fai-boot` from the
working copy. The script gives it a temporary copy of the kit's client,
adapter and SDK, verifies the new installation, runs the requested command
and removes the temporary files. Arguments after `--` go to the rebuilt
client. The build log goes to stderr so JSON from the requested command
remains readable on stdout. Build failures stop before the trial runs.

The installed compiler can reuse its warm database and cached objects.
Use `--no-daemon` before `--` for a fresh producer process too. The trial
itself always runs without a daemon and never changes the installed kit.
The standard library, runtime, adapter and client come from that kit;
refresh the kit separately when editing those components. See
[retiring the Rust compiler](../docs/BOOTSTRAPPING.md#retiring-the-rust-compiler)
for the remaining build dependencies.

## Choosing an optimization test

Start with [OptimizationControlTests](../compiler/tests/OptimizationControlTests.fai).
There is a named case for each of the 21 settings in
[FunctionalOptimize.Options](../compiler/src/core/FunctionalOptimize.fai).
Each checks which setting the driver changed, a specific transformation,
the emitted object and worker code, an unchanged warm read, a source edit,
a fresh compile, restoration and the original snapshot. For deeper behavior,
run the suites below, using the same command pattern as above.

| Question | Fai suites in [`compiler/tests`](../compiler/tests/) | Executable checks in [`compiler/perceus/tests`](../compiler/perceus/tests/) |
|---|---|---|
| Which arguments are borrowed, transferred or duplicated? | `ReferenceCountTests`, `ForwardingLawTests`, `BorrowSlotTests`, `BorrowScanTests`, `TreeScanTests` | `LifetimeTests`, `FixedSpaceTests` |
| Which dead cell supplies a constructor or a call? | `ReuseLawTests`, `ResetTests`, `ReusePathTests`, `DriverCacheTests`, `OwnershipEditTests` | `RebuildTests`, `PerceusTests` |
| Can a captured environment live on the stack? | `EscapeTests`, `ForwardingLawTests`, `NativeCallbackTests`, `CompositionTests` | `LifetimeTests`, `MapOwnerTests`, `PerceusTests` |
| Can a map move its elements? Can stages interleave? | `SlotTransferTests`, `ProductStoreTests`, `PipelineTests`, `ModuleFusionTests`, `IterationTests` | `MapOwnerTests`, `OrderTests`, `LifetimeTests` |
| Can a loop omit a bounds, ownership or layout check? | `IndexProofTests`, `ArrayBoundsTests`, `BufferLoopTests`, `ArrayLayoutTests`, `NativeArrayTests` | `FixedSpaceTests`, `BufferSpaceTests` |
| How do arguments, results and fields travel? | `SpreadTests`, `StateLayoutTests`, `SumLayoutTests`, `OwnedReturnTests`, `ConstructorLayoutTests`, `IntegerBoxTests` | `MapOwnerTests`, `RebuildTests`, `PerceusTests` |
| Can a value or call disappear without losing an effect? | `ConstantTests`, `InlineTests`, `DictionaryChoiceTests`, `DemandedResultTests`, `LocalCellTests`, `NativeLiteralTests` | `OrderTests`, `LifetimeTests` |
| Can recursion become a constant-stack loop? | `ScalarRecursionTests`, `TailCellTests`, `MutualLoopsTests`, `ScalarLoopTests` | `FixedSpaceTests`, `RebuildTests`, `OrderTests` |
| Do string, byte and array buffers grow or copy as expected? | `NativeTextTests`, `DecimalSlotTests`, `SliceTests`, `NativeCellTests` | `TextSpaceTests`, `PerceusTests`, `BufferSpaceTests` |
| Does an edit invalidate exactly the affected code? | `EditGuardTests`, `FunctionalBackendTests`, `WorkerOwnershipTests`, `FingerprintTests`, `QueryIndexTests` | Repeat a selected test after editing its implementation |

The compiler tests exercise the implementation directly. For example,
`ReuseLawTests` predicts the backward storage search by popping a stack
for each width, and `ForwardingLawTests` predicts the backward borrowing
and escape analyses by following call arguments forward. Deliberately
invalid ownership schedules must fail before reaching native emission.
The executable tests check actual answers and lifetimes, including cases
where two implementations could agree on an incorrect result.

To confirm that a particular allocation assertion detects the loss of
an optimization, use an instrumented Linux x86-64 kit built from the
current `compiler/src`:

```sh
python3 -B scripts/bootstrap_costs.py --kit "$kit" --control no-reuse
```

The command first runs the complete native package with the default build.
It then builds identical workload sources with the given optimization
disabled, and runs the same Fai assertion against that executable. The
answer and final release checks must still succeed. The selected test
must fail specifically on a higher allocation count. A compiler error,
crash, timeout or another failing assertion about the answer fails the
command. Omit `--control` to run all the allocation controls. Borrow masks,
ordinary bounds checks and shadow checks have direct instruction tests:
each can change the emitted program without changing its allocation count.

## Reference and rebuild commands

The following reference comparisons document the transition from the Rust
compiler. Use the original comparison revision for historical replays. They
require the Rust compiler sources and tools, and run separately from the
self-hosted build and required CI checks.

```sh
python3 scripts/bootstrap.py seed
python3 scripts/bootstrap.py check
python3 scripts/bootstrap.py sdk
python3 scripts/bootstrap.py reference
python3 scripts/bootstrap.py syntax
python3 scripts/bootstrap.py queries
python3 scripts/bootstrap.py native
python3 scripts/bootstrap.py scalar
python3 scripts/bootstrap.py functional
python3 scripts/bootstrap.py data
python3 scripts/bootstrap.py services
python3 scripts/bootstrap.py inventory
python3 scripts/bootstrap.py baseline
```

`seed` reads the exact revision in `seed.toml` from local Git history. A
shallow clone must fetch that commit first. It checks the source fingerprint,
lockfile, Rust and Cranelift versions before calling the shared compiler bundle
builder. The builder uses a matching local bundle or builds with `--locked`.
Use `--no-build` to require an existing bundle. For a fully offline Cargo build
set `CARGO_NET_OFFLINE=true` after fetching dependencies. `ci` is the default
profile; `--profile package-dev` selects the optimized assertion-enabled build.
The executable is probed again and its provenance and checksum recorded under
`target/bootstrap/seed/`. A seed update must change the reviewed pin and
demonstrate compatibility with the compiler sources. Keep the old revision
available in Git.

`check` verifies formatting and types, builds a private executable, tests
the frozen package and publishes `target/bootstrap/stage1/fai-boot` on
success. It probes both success and error responses in a fresh directory.
`main` returns `Unit`; process success alone cannot establish request success.

Linux CI uses `check --test-with-candidate`. This exports the SDK and runs
the named suites with the just-built Fai compiler through a temporary
private installation. One package request prepares the code, and each
case runs in a fresh worker. The runner checks every source declaration,
location, package identity and result. It forbids focus and uses seed 42,
128 trials and size 100. The default `check` retains a separate replay
through the compiler that built the executable. When that compiler is
the Rust seed, it retains an independent lowered program for each selected
suite. The harness bounds that storage by running at most two test files
concurrently, each in a fresh process against the complete package.
`--fai /absolute/path/to/fai` checks compatibility with another compiler, as
in CI. This bypasses seed selection. The executable currently supports
`identify`, `syntax FILE...` and `format FILE`. The latter reports JSON with
the formatted source or located diagnostics, leaving the file untouched.
Individual inputs are limited to 16 MiB of valid UTF-8.

## Native SDK

`sdk` exports **the current checkout's** Rust runtime and embedded standard
sources. The compiler producing a Fai binary and the runtime used when that
binary builds another program have independent identities. The exporter uses
the archive and ordered native library flags captured by `fai-driver`, including
bundled import libraries. `runtime-abi.json` contains machine word size, layout
offsets and header masks from `fai-runtime`. Changes to their interpretation
require a runtime ABI version update and matching consumer checks.

The SDK is stored under `target/bootstrap/sdk/<manifest SHA-256>/`. Validation
requires that exact digest, matching target/profile/ABI and every recorded file,
including standard-library sources. The link probe runs after moving the kit
and uses empty Rust homes. Only a kit selected by the trusted build environment
may supply standard sources. A project cannot nominate its own privileged files.

## Native client qualification

On any [listed host](../scripts/release-targets.json), use the pinned native
Rust toolchain and the system linker. Windows requires the corresponding MSVC
developer shell. From a clean checkout with the seed commit in Git history:

```sh
python3 -B scripts/bootstrap_portable.py
```

The command verifies the seed sources for this host and builds three compiler
generations. The two self-builds use fresh output and cache directories.
Each run copies the selected host tools into its own `host-tools` directory
and checks the copies against their original digests. A concurrent Cargo
test can replace its adapter with another feature selection. The native
run keeps using its selected copy and verifies the producer, adapter and
linker identities again before recording each generation.
It compares the reachable sets, canonical typed and owned IR, instructions,
calling conventions, target object bytes, and linked executable bytes. The
Linux isolation run below separately inventories every process and link input.

`target/bootstrap/native/run-*/candidate.zip` contains a private `bin/fai`
entry, `libexec/fai-compiler`, `libexec/fai-clif-adapter` and a complete
`sdk/` (`.exe` suffixes on Windows). The command extracts to a different
path, checks all file digests and verifies that repacking yields the original
archive. ZIP order, timestamps and modes are fixed. The manifest identifies
the client, compiler, adapter, target, source and SDK. Trust the archive's
source before executing it. Startup verifies the installed set; a damaged
kit or missing compiler fails closed. Restore the complete verified archive
or use the existing Rust compiler to recover.

The installed client selects the Fai compiler only when invoked explicitly.
It shares project loading and public serialization with the Rust reference.
The two builds have separate daemon endpoints and object identities. The
comparison runs both in fresh homes, with application arguments, changed
sources, package locks, dependency aliases, development scopes, shared native
libraries, named suites, JUnit and ordinary examples. It also exercises LSP
over stdio with both position encodings and compares warm edits, declaration
movement, typed document reuse, native invalidations and disk cache reuse
across a process restart. Results are under `compatibility/` and `workspace/`.
A supervised test pauses on a loopback socket after the first live event.
The same daemon must diagnose a new edit while that test waits. Once released,
the test reports its original assertion coordinates and the daemon accepts a
repair. Piped execution checks UTF-8, CRLF input, EOF and separate stderr.
For ordinary comparisons, named-worker preparation and execution each have
a two-minute budget. Separate deadline checks bound a nonterminating suite
description, cancel a sleeping case, retain its fixture's output and cleanup
failure, and verify that the next case can still run. An application-reported
error containing the word “deadline” must remain an operation error.
The top-level language samples share one source group so cross-module
references resolve. Both clients check and format that group, compare all
symbol signatures and run the stream pipeline with its known result.
Separate inputs check pure stream initialization and mixed effects in
conditional branches. Both clients also run the row-polymorphic sum over
an empty list and over concrete records with extra fields.
The store sample runs through JIT and AOT. Its product label uses three
infix concatenations. Symbol, reference and call queries must preserve the
locations of all three `Prelude.++` uses after direct operator lowering.
Both clients run the complete top-level and store sample suites, including
the named filesystem case and the intentional skip, with seed 42 and 128
trials per property. Only elapsed time is removed from the JSON results.
File outlines exclude foreign declarations while symbol queries retain
them. The editor comparison adds and removes a nested native declaration
in an unsaved buffer and verifies that its wrapper remains in the outline.
Capability queries preserve nested interface names and the order of distinct
dependencies after a source edit. Traversing an embedded module gives the
same result before and after a request for its detailed call sites.
Startup diagnostics cover missing and invalid entries, custom builder arity
and mismatched arguments, including the selected runtime's declaration.
Both JIT and native code apply a function-valued `main` to a custom record
whose extra fields affect the required offset.
The directory replay also keeps a broken file visible to workspace checks,
builds an independent entry, then adds and removes its only call into that
file. An unsuccessful build must preserve the previous executable.

Diagnostic comparisons use the full public JSON from both clients. Edits
exercise type and effect arguments, callback variance, record patterns,
inaccessible constructors, or-pattern bindings and native signatures.
For duplicate modules they check primary and secondary header locations,
including a duplicate of an embedded module. The project must check cleanly
again after removing the invalid files, with the original daemons still running.
One edit sequence keeps two callers of a private function in place while
introducing a wrong branch, an independently wrong argument and an unfinished
signature. Both installed clients must locate each error once, keep the
caller's inferred type, update it after repair and reproduce the initial
response after reversion. The native comparisons also exercise recursive
branch conflicts, over-application and the effects of a rejected initializer.

The generator comparisons run properties over opaque HTTP headers and
lists of headers, then shrink a false law to one empty name/value pair.
They add a custom generator, make it ambiguous, and restore the original
source in the same session. User access to the SDK's internal generator
must still fail. The clients also compare diagnostics for an uninhabited
type, a projection without a known field offset and a missing match arm.

The frozen compiler project contains the complete library, both executable
entries and all compiler test modules. Both clients check the test directory
in its package role and execute a named document edit test. They compare
the complete symbol results, including inferred variables shared between
record fields and function results. The private client receives one document
per frame. The workspace check verifies initial delivery, retention by digest,
source movement and a change to a callee's type that also updates an unchanged
consumer. The index becomes visible only after the full source set arrives.
Both clients build the
`fai-boot` executable through its manifest.
Each resulting compiler checks its own sources against the relocated SDK.
The checks must agree on signatures, local types and query work. The package
builds use different producing compilers, so their two binary digests are
reported separately from the byte-for-byte generation comparison above.
Both clients also build `query-work`. Each executable measures 64 syntax
edits and 64 scalar edits with five unrelated modules. Each invocation must
report one explicit allocation interval, balanced owners and identical query
work. `compatibility/query-measurements.json` records each executable's
counters separately, including peak RSS on Linux.
Each host also copies the tracked source-package manifests and Fai files,
including the workspace's path replacements. Both clients resolve the entire
workspace offline for that host. They must produce identical locks covering
every member. With those pins frozen, both clients check each publishable
library's source directory independently, then every complete member,
including private examples, executable scopes and test sources. All diagnostics,
including warnings, must agree. Two package queries also check the inferred
effects of `CompressionStreamSpec.collect` and `GzipSpec.producer`. A pure
callback must keep a reader's effect open, and creating a response must
leave the write effects on the deferred function.
The comparison retains the native lock and
source checksums. Test bodies and integration programs have separate runners.

In the package build comparison, a module shadows a prelude name and exports
an integer formatter. A whole-package check reports the warning. An executable
only reports it when the file remains linked: passing the formatter as a
function or changing the argument to `n + 1` keeps it live. Forwarding `n`
directly lets the primitive replace the call. The comparison builds and runs
both versions across edits and reversion.

The **Private compiler compatibility** workflow uses five native CI hosts:
Linux and Windows on x86-64 and ARM64, plus macOS on Apple Silicon.
The [CI selection](../scripts/bootstrap_portable.py) takes runner and deployment
settings from the [release catalog](../scripts/release-targets.json).
Intel macOS remains available for explicit local builds and manual compiler
releases. While the workflow is outside the default branch, push a reviewed
revision on `bootstrap/production-compatibility` with `Fai-Qualification=native`
in the head commit message to request the native runs. The comparison job checks
the exact source revision, assertion settings and each installed tool identity.
All five hosts must agree on compiler signatures, local types, reachable
definitions, typed IR, representations and ownership, down to the block count.
Instruction encodings, object bytes and linked executables are compared between
the two builds on each host. The summary includes the digest of each private
archive as well as the matching native executable digest. To repeat that
check, download the five `compiler-report-*` artifacts into an empty directory and
run `python3 -B scripts/bootstrap_portable.py --verify-reports DIRECTORY` at
the recorded commit. The workflow has read-only repository permissions. It
does not install a default compiler, create release tags or publish a release.

The [Fai 0.2.0 comparison](RELEASE_COMPARISON.md) covers changes since the
pinned Rust seed. It authenticates the published compiler, checks a separate
chain of self-builds, and describes the cases with independent expected results.

## Reference observations

The Rust reference comes from the working checkout and records its own build
identity. Outputs go under `target/bootstrap/reports/` and can be regenerated.

- `reference` enumerates tracked `.fai` files in stable order, or takes an
  explicit list of source paths. `syntax.jsonl` starts with a versioned compiler
  header followed by one row per file. Each row includes the path, SHA-256 of
  the exact bytes and an `observation` object. Tokens and trivia carry kind
  and half-open UTF-8 byte ranges. Syntax arenas use local indices and symbol
  spellings. Diagnostics include codes, severity, ranges and messages.
  Erroneous input has a null formatter result. `features.json` counts syntax
  forms per file, including compiler sources and fixtures.
  `bootstrap/fixtures` deliberately includes malformed programs. Keep them
  outside ordinary package checks and preserve the original bytes.
- `compare reference.jsonl candidate.jsonl` compares two streams, reporting
  the first differing file and field. Different producer identities are expected;
  a different input, missing row, duplicate or empty stream is an error.
- `syntax` compares the Rust and Fai implementations, then reparses and
  reformats the successful outputs. The default corpus includes tracked Fai
  sources and reproducibly generated malformed and deep inputs. Explicit
  files narrow the comparison. Use `--candidate target/bootstrap/stage1/fai-boot`
  to reuse a checked binary; otherwise this command runs `check` first.
  The reference and candidate streams are kept in the reports directory.
- `queries` builds an instrumented Fai executable that edits comments in a
  warm workspace with an outstanding reader snapshot. It checks work counts
  with five and fifty unrelated files, then bounds live space, allocator
  backing and array copies as revisions grow from 64 to 10,000. Process RSS is
  reported independently in `queries.json`. A second series edits a signed
  scalar function and demands a forwarding caller's machine code. It retains
  an old reader and checks that execution and edge counts stay independent of
  unrelated modules. Use the assertion-enabled seed or
  `--fai` with an instrumented compiler.
- `native` exercises the [object protocol](PROTOCOL.md) through the Fai
  `list-kernel` command. `--candidate` can reuse a checked binary. The Rust
  reference exports a typed `List Int -> List Int` function before ownership
  insertion. Fai recognizes a restricted, pure spine transformation, normalizes
  the locals, inserts ownership operations and emits a destination-passing
  native loop. Other shapes return errors. Both the Fai verifier and the Rust
  reference-count interpreter check the chosen operations. Only the Fai
  compiler invokes the adapter for the candidate. The harness links the Rust,
  Fai and reuse-disabled objects independently against the same C caller.
  It verifies every transformed element, original shared values, full-width
  integer wrapping, allocation deltas, complete release, cold/warm cache use,
  corrupt-entry recovery and compiler identity isolation. `native.json` keeps
  total process, adapter read/validation, machine compilation and linking times.
  This experiment still uses Rust for source-to-Core translation.
- `scalar` starts from Fai source. The Fai compiler itself parses, resolves,
  infers, optimizes, verifies, emits and links. The Python harness supplies
  paths and checks results against known answers and the independent Rust
  compiler. It checks inferred types (expanding the `Runtime` alias in both
  implementations), error codes and byte spans, full-width division,
  short-circuiting, strict effects, direct calls and allocation-free tail
  recursion. It compares every warm revision with an isolated cold build,
  including object identities and bytes. `scalar.json` retains the low-level
  programs, counters, edit events and timings. Each build separates Fai
  encoding, file staging, adapter invocation and cache publication, and
  linking in wall-clock milliseconds (short intervals may be zero). Adapter
  read, decoding/validation, compilation and write costs use monotonic
  nanoseconds. Each invocation processes up to 32 independent objects.
  Use `--candidate` to select
  an already built `fai-boot` and `--fai` for a local Rust reference.
- `functional` uses the same source-to-native path for generic programs,
  closures, recursive unions, matches and lists. The reference tool checks
  signatures and jointly rendered local types, preserving variable sharing;
  the harness verifies the names before normalizing variable spelling and
  unambiguous nominal qualifiers. It runs Rust's reference-count interpreter
  on the reference definitions and on a per-block projection of the Fai
  compiler's actual ownership actions. Removing one reset must fail.
  The closure fixture retains a returned partial application across a
  separate list traversal. Its local map callback can stay in the caller's
  frame. `no-stack` must allocate both prefixes and the two local closures.
  Another fixture uses the same cell for arithmetic and a direct return
  of a matched field. Only the arithmetic helper borrows the cell; the
  `no-borrow` control makes both calls take ownership.
  `functional.json` also records negative fixture ranges, native outputs,
  the compiler's edit work, adapter transport, object bytes by digest, live
  and backing storage, and process RSS. The C probe calls the Fai-generated
  list function directly, keeping console formatting outside the measurement.
- `data` uses an SDK with authenticated collection, primitive, Option and
  Result sources. The default builds the candidate with the pinned seed and
  compares it with the **current** Rust compiler. The current reference has
  corrections for parameter patterns, row identity and numeric literals.
  `--candidate` and `--fai` select already built binaries. The independent
  compiler, semantic oracle and SDK must have matching source identities.
  `data.json` retains shape and ownership checks, negative locations, native
  output, object identities, resource counters and timings for the fixtures
  and twelve algorithm programs. The generated-loop edit sequence compares
  every revision with an isolated clean build, including executable bytes.
  A helper body edit should replace just the loop that contains its arithmetic.
  Shadow checks re-run elided bounds tests with a distinct runtime failure.
  The controls use identical program text; short runs separately check live
  and backing storage as iteration counts increase. Instrumented elapsed
  times include process startup and provide local diagnostic information.
- `services` checks the compiler's own source group and builds a native
  compiler from it. It checks every ownership block with the independent
  interpreter, including generated functions. It compares reference
  signatures, local types and error spans, JIT and AOT outputs, contract
  failures and shrunk values. Worker checks cover timeouts, traps, continuation
  after failure, named discovery and isolated case execution. The session
  checks replay edits, failed checks, moved diagnostics and repairs against
  fresh databases. With dictionary reduction disabled, `InterfaceDispatch`
  still loads three permanent instances and uses indirect calls. The separate
  `CapturedDispatch` fixture captures a different integer on each iteration.
  It checks both the allocation delta and the order of the receiver effect,
  intervening statement and argument effects.
  `Forwarding` exercises a shared callback bound and a deferred response
  through JIT and two native builds, one with inlining disabled. The
  [callback generator](../scripts/bootstrap_effects.py) tests 2,391 distinct
  definitions in a changing workspace. For each revision the Rust compiler
  checks the same source afresh. Compare inferred signatures on accepted
  definitions and ordered diagnostic codes, byte ranges and messages on
  rejected ones. An unchanged request must execute no queries, and restoring
  the first revision must reproduce its bindings and diagnostics.
  A second [comparison](../scripts/bootstrap_equations.py) constructs every
  ordered pair of 48 branch expressions over three shared parameters. An
  independent substitution algorithm checks 400 principal types, 1,768
  incompatible types and 136 occurs-check failures. It checks every argument
  and result together, including repeated variables. The Rust and Fai checks
  must agree on each accepted signature and every diagnostic's message, code
  and exact UTF-8 range. Rejected definitions must stay out of the checked
  binding table.
  `services.json` records the inputs, controls, executable
  identity, timings, allocation counters and query events. See the
  [compiler guide](../compiler/README.md#compiler-services) for the private
  protocol and the scope of the local row experiment.
- `inventory` loads the compiler through its frozen package session, checks
  the package and embedded standard library, and enumerates the actual native
  definitions, primitives and foreign calls in the entry's worker bundle.
  Tests and unrelated projects are never mixed into a global user module scope.
- `baseline` records the Rust compiler's cold and warm query work for five and
  fifty unrelated modules. It checks object invalidation on body, comment,
  ownership and revert edits. It also JIT-runs the existing unique/shared list,
  fusion and scalar replacement controls with independent answers. Each
  optimization is disabled and restored on the same database. The run rejects
  leaks, missing savings and mismatched answers. Object counters, backing
  storage and process RSS have different accounting domains. The elapsed times
  include tracing and serve as local observations only. Use the separate
  [uninstrumented benchmarks](../docs/BENCHMARK.md) for speed comparisons.

## Compiler self-build

This is a **reproducibility check**. With the source, SDK and build settings
fixed, the Rust-built Fai compiler produces generation 2 and generation 2
produces generation 3. We ask whether the two outputs are identical, down
to their machine code. Both copies can share a bug. Use the
[Fai tests](#running-one-compiler-test) for ordinary correctness and
optimization work, and this check for candidate qualification.

Run on a native Linux x86-64 system with GNU `cc`/`ld`, `ldd`, `strace`
and Bubblewrap with user namespaces enabled. The full Git history must
include the revision in `bootstrap/seed.toml`. Python 3.11+ and the pinned
Rust toolchain prepare the tools. Run the commands serially; each retains
its evidence under `target/bootstrap/`.

```sh
python3 -B scripts/bootstrap.py self-build
python3 -B scripts/bootstrap.py qualify --no-build
python3 -B scripts/bootstrap_report.py
```

`self-build` verifies the Rust seed (generation 0), builds generation 1 in a
frozen copy of the private package with an empty seed cache, and uses the
Fai-written compilers to build generations 2 and 3. Each rebuild receives a
new copy of the producer executable, Fai sources, adapter and SDK, an empty
cache and an empty output directory. The guest sees these paths and a
specific inventory of host linker tools, startup files, dynamic libraries
and linker scripts. It has its own process and network namespaces. No
checkout, seed, Cargo target tree, or prior build directory is mounted. The
host harness supplies the command and checks the result. The Fai compiler
itself selects definitions, analyzes ownership, constructs instructions,
submits batches and invokes the linker.

`strace` records each executed tool and its arguments. A separate C link
establishes the host input order. The comparison checks the GNU link map,
the precise adapter requests and replies, cache payload integrity, compiler
types and diagnostic work, linked definitions, typed and owned IR, machine
signatures, instructions, object files and executable. The system directory
aliases `/bin`, `/lib` and `/lib64` resolve to their `/usr` counterparts.
All guest source and artifact paths are fixed. No timestamps, object sections
or linker identifiers are stripped. Timings, process IDs, temporary host
paths and cache keys containing the producer identity vary independently of
the compared bytes.

`qualify` revalidates the saved rebuild and runs the following checks.
`--no-build` requires an existing pinned seed; the current adapter, SDK
exporter and oracle still use Cargo. Use `--part NAME` to run one check
independently. After separate runs, `--part summary` checks every evidence
index and its associated input and output digests. The report renderer also
accepts `--directory PATH` pointing to an extracted evidence archive.

| Name | What it checks |
|---|---|
| `programs` | Known answers and seed execution, JIT and AOT through all three compilers, diagnostics, allocation controls and machine signatures |
| `refusals` | Missing compiler source, modified Prelude and a compiler type error, all before any native output |
| `mutations` | Changing one diagnostic or a reachable arithmetic helper changes exactly the expected object and the resulting compiler's behavior |
| `ownership` | Independent Rust interpretation of all projected ownership blocks, including synthesized loops, from each compiler. For linked code, reconstruct each verifier input separately from the saved owned IR. |
| `controls` | Generation 2 and five copies built with one mechanism disabled, all compiling the same complete compiler sources with default settings |
| `space` | Repeated fixed-size source edits, with different counts of unrelated modules, measuring work, memo count, allocation, backing and process RSS |
| `edits` | Warm checks and builds after a comment, a private edit, an error, movement, a signature change and a repair; compare every revision with fresh outputs |
| `tests` | A compiler command edit breaks a named test, then a repair restores it. Fresh and warm diagnostics and test observations must agree. |
| `suites` | Run the private compiler tests with the pinned seed and all three compilers, checking the entire set of case identities |
| `cases` | Run the selected Rust compiler tests, replay their inputs and supported assertions against generation 2, and compare the resulting coverage inventory |
| `clients` | Run the original CLI, native and language-server integration tests against a relocated installation using generation 3 |

`suites` runs the seed's per-file checks alongside one complete Fai run at
a time. The three generations and the ordinary discovery control each have
their own output directory. They read the same frozen sources, checked again
after the workers exit. The verifier compares the saved reports only after
both the seed and the self-builds finish. Timing measurements run separately.

`controls` relinks the same native objects with a release runtime for
timing. An assertion-enabled runtime reports Fai allocations, copies,
peak live storage, retained backing and peak RSS in a separate process.
The emitted instruction identities, types and work must agree between
executions. Warm build and test timings also use the counter-free runtime.
Wall times on a shared machine are observations; the guards use equal
answers, work counts and storage bounds. See the [compiler protocol](../compiler/README.md#comparing-compiler-generations)
for the checks inside a compiler profile.

`reports/self-build-ci.json` selects the verified run under `rebuilds/`.
`reports/qualification-ci.json` is published only for a complete comparison.
The manual **Compiler qualification** workflow runs the same commands and
keeps raw artifacts for 14 days. While the workflow is outside the default
branch, a push to `bootstrap/self-build-qualification` or
`bootstrap/production-compatibility` requests this run only when the head
commit includes `Fai-Qualification=isolated` in its message. On the client
branch, include `Fai-Qualification=native` as a separate line in the same
commit to run both independent comparisons on the exact same source.
The job builds a checksum-pinned
Bubblewrap on Ubuntu 22.04 and checks that nested user namespaces are disabled
inside the isolated build. The compiler and SDK in an archive are
executable native code; only execute trusted artifacts. To recover from a
failed comparison, keep the failed run, verify the original seed and build
in a new directory. Neither installation nor the public release channel is
changed by this workflow.

## Timing implementation edits

On Linux x86-64, start from a clean committed checkout with the pinned
toolchain and Cargo dependencies available offline. Use the directory
containing `candidate.json` from the matching native comparison:

```sh
python3 -B scripts/bootstrap_feedback.py "/path/to/relocated candidate" --jobs 4
```

The script verifies the candidate against both source inventories, extracts
the commit to scratch storage and times the implementations in sequence.
Each workload has a setup run, an unchanged read, then five distinct edits
and their repairs. A backend edit replaces integer addition with subtraction,
multiplication or one of three shifts. A command edit renames the compiler
identity command. Each test must fail at the original assertion on the edit
and pass again after repair. The script exercises linked binaries outside
the timed interval, checking the requested name or a compiled arithmetic
probe. It rejects extra object emissions and inference work on a local edit.
The three shift constructors introduce fresh lookups in the edited function.
To catch a loss of the workspace index, each changed diagnostic request,
including errors and repairs, must visit at most 2,048 dependency edges.
The five substitutions together may retain at most five extra query results.

The table reports wall-clock medians for the five edits. Diagnostics time
a request in a live Fai workspace containing the compiler, tests and benchmark;
the two Cargo checks select either the backend crate or the complete CLI graph.
Fai test and build requests use a persistent session and the native `ci` kit
with allocation counters. Rust uses incremental Cargo `dev` and `test` builds
with debug information disabled. Each Cargo invocation includes process
startup. These are developer workflows; they do not measure language-server
latency or optimized program speed. `target/bootstrap/feedback/run-*/` retains
individual observations, tool and source identities and host settings.

### Timing both installed compilers on the same source

```sh
python3 -B scripts/bootstrap_client_feedback.py "/path/to/relocated candidate" --jobs 4
```

Use the relocated candidate beside `native.json` and `host-tools/` from
native qualification. Each of `check`, `test` and `build` gets a fresh copy
of the Fai compiler package and its own pair of daemons. Each client uses
a separate home, socket directory and cache. Both see identical source bytes,
paths and arguments. The first client alternates across the five edits.
The script checks daemon process IDs before and after the sequence. Use
`--scratch` with a short directory path if needed for Unix socket names.

`check --no-examples tests` includes invalid edits and checks the exact UTF-8
byte range of each error. `test` selects the addition instruction test and
checks its structured failure. `build` links a new compiler, which then
runs a small arithmetic program outside the timed interval. Each repair must
restore the original executable for that client. JSON comparison omits only
the reported test duration. `target/bootstrap/client-feedback/run-*/` keeps
the original replies and timings. The command measures end-to-end CLI latency,
including package loading, serialization and the client process.

## Comparing compiler tests

`python3 -B scripts/bootstrap.py qualify --no-build --part cases` discovers
individual Rust tests from Cargo's test binaries. Its first run of each
binary uses the Rust compiler. A development-only dependency,
[`fai-test-cases`](../crates/fai-test-cases/), records source groups, assertion
inputs and observations during execution. A failing or incomplete reference
run stops the comparison. The private Fai workspace then receives the source
group and requested definition. Expected answers stay in the host process.
Disk inputs have ordinary user privileges. An embedded source is selected by
module name only after checking its exact bytes against the SDK.
The compiler libraries, syntax imports, formatter and reuse suites also
run their property tests with `PROPTEST_RNG_SEED=42`. Each generator keeps
its original trial count. Both invocations ignore external case limits and
persisted failures. The comparison counts tests, distinct inputs within a
test and observation requests separately. For example, a generated forwarding
graph has one source group and a separate ownership check for each function.
Generated arithmetic programs run through the JIT and native linker before
the Rust evaluator receives the Fai outputs. For tests of private solver
objects, named Fai properties independently check unification, reification,
variable sharing, row offsets and match coverage.
The dedicated `properties` binary exercises generated Int, Float and Boolean
expressions, closed records, constructor counts and Boolean record truth tables.
The two checks of each determinism input use independent Fai databases. The
comparison retains every generated diagnostic's code, severity and byte range.
An invalid definition may still have a written signature. Inspection reports
that declaration separately; the rejected definition has no executable binding.

For constructors, `inspect-layout` reports the declared fields after physical
alias expansion, the raw Float bitmap, the possible immediate and boxed tags
and the traversal safety decision. The reader checks the bits against the
field types, follows all reachable alternatives and returns the measured
layout to the Rust helper. Two tests combine multiple observations in Rust;
the corresponding Fai tests also exercise the Fai join. A separate native
[program](fixtures/qualification/VariantFields.fai) exercises construction,
reuse, first-class calls, generic fields and both recursive link offsets.
[WideFields](fixtures/qualification/WideFields.fai) checks the last raw
Float bit at slot 63 and the first uniform Float at slot 64. A direct
constructor, a first-class call and a partial application must preserve
the exact values through task transfer, equality and dictionary lookup.

The option tests put each Rust type into a Fai identity signature in its
original declaration scope, spelling `Prelude.Option` explicitly to preserve
its identity. They check the direct and first-class conventions and repeat
with `no-options`. For the source-based fingerprint tests, every key comes
from an empty cache in a new compiler process. The verifier recomputes it
from the exact instruction bytes and build identity, checks the emitted
object against independent emission and compares all pairwise equality
relations. The two compilers have different fingerprint formats.

Closure placement is checked at the same stage as the original Rust predicate:
before helper inlining, with the captured lambda or partial application still
present. The runner also inspects ordinary optimized code. `after-inline:same`
means the predicate still holds there; `after-inline:arithmetic` records a
saturated lambda that became a raw addition. The escape edit test observes
the caller's storage decision and query executions across a comment and a
change to the helper's retention of its argument. The layout and callback
checks verify each loop edge against the ownership graph. Dictionary predicates
follow physical field reads and split components to their indirect calls.

One Rust instruction predicate rejects every load at offset eight in a
generic list head. The compiled Fai entry uses exactly that offset for the
first field after a compact header. The comparison retains the failure and
checks the nonempty branch, the single word load, the acquisition of the
loaded value and its return. A second load through a descriptor would fail
this check.

All cases in the Rust driver's `build_tests` and `cache::tests` modules have
their own selection. Nine original execution assertions take Fai-built
executables, public closures or serialized workers. The remainder run on the
Rust driver with named Fai counterparts. The cache worker also runs with its
input directory explicitly set. The checker verifies its incompatible entry
and executes the resulting program. For Fai, a control changes the supplied
build identity, places the same marker at the other identity's object key and
checks every miss and subsequent hit.

Two driver counterparts have different outcomes. Fai accepts a first-class
`(<)` and runs the original example, printing `lt`. The Rust build rejects
that form. Also, a recursive record builder can return a permanent record at
its base case, so replacing that record with a remote constant leaves the
Fai caller's entry unchanged. With `no-static`, the literal is constructed
dynamically and the same edit changes the caller's reuse convention. A
variable field also exercises that transition with normal settings.
The [driver checks](../scripts/bootstrap_driver.py) retain the caller objects,
verify the exact symbol on both sides of the edit, and compare clean builds.
They check a retained alias and compare allocation counts and peak live and
backing storage over 64 and 16,384 updates. A separate `no-tokens` invocation
of the same 64-update program must allocate 63 additional records.

Ten Core edit tests also submit their exact revisions to the Fai compiler.
Each comparison checks the caller, generated loops and lowering events against
fresh results. For example, `List.sum (List.map Helper.step xs)` can fuse
when `step` has a bounded, total scalar body. Only the Boolean result of the
proof crosses the module boundary. Changing `x + 1` to `x + 2` keeps the
caller and its loop cached. Changing the callback to `1 / x` reinstates
`List.map`, preserving strict trap order. Linked and JIT comparisons check
both sequence types and a partial callback with fusion enabled and disabled.

The `cases` check also compares the public `check --no-examples` command
on distinct ordinary source groups from `fai-types`, `fai-resolve` and the
`cross_module`, `fixtures`, `local_inference` and `real_world_locals`
integration binaries. This includes fixed negative fixtures. Each compiler
uses a separate daemon across replacements, additions and removals. Both
commands have the SDK loaded, including for programs originally tested in
a bare database. Their exit codes and complete diagnostic JSON must match.
`diagnostics.jsonl` records every input digest and both replies in order.
The verifier independently derives line and scalar-column coordinates from
the primary, secondary and suggested-edit byte ranges. A label in a standard
module must match that module's authenticated SDK source.
Generated programs retain their original property checks separately. These
additional observations do not change the test counts or replace checks
in the original source environment.

### Comparing the compiler's own types

The Rust oracle's `bindings` command and the Fai compiler's `inspect`
request independently check the frozen compiler library. Each supplies
structural types for every definition and named local, including the
whole-value binder in an `as` pattern. The verifier preserves declaring
module names, nominal types, row tails, argument order and the distinction
between effects and values. It aligns repeated binder names in their
original order. The top-level type and local environment are separate Rust
queries, so each has its own variable numbering. All the locals in a
definition share **one** renaming.

Every `public` and `internal` signature must match exactly after renaming.
The Fai compiler also generalizes certain private local functions, aliases and
partial applications. For example, `ArrayBounds.exclude` applies a local
function to an entry frame and passes it to a fold over additional frames.
Fai infers two independent record tails; Rust requires the same tail in both
positions. A substitution that identifies the two recovers the Rust signature.

[`type-specializations.tsv`](type-specializations.tsv) lists every nonidentical
private signature and local environment, with a digest of each complete type
vector. `record` marks a variable filled with a record (including residual
fields), `concrete` another type constructor, and `sharing` variables mapped
to the same reference variable. These categories can overlap. The verifier
must reconstruct the Rust vector exactly by applying one substitution to
the Fai vector. It cannot remap a variable independently at a second local,
invent a missing field or change a nominal type. This checks specialization
in one direction; the two schemes can accept different programs.

`cases` retains both type inventories and the substitutions in
`observations/types/`. Review a change to the generated TSV against those
files. A new difference, a changed recorded type vector or a missing
definition blocks qualification.

### Other recorded inputs

The [analysis driver](fixtures/analysis/) is a separate Fai executable
for tests whose input is a type, constraint graph or ownership program.
It receives no Rust answer or test name. Each response includes the input
as reconstructed by Fai. The [reader](../scripts/bootstrap_analysis.py)
checks the operation order, results and driver identity before the Rust
helper receives a typed answer. These synthetic programs are data for
analysis; they never reach the native emitter.

- **Bounds:** record every transfer, comparison, chosen branch and query.
  The driver constructs ANF blocks and uses `IndexProof` and `Bounds`.
  The reader checks both sides of every guard, register operands and
  intervals. For the two wrapping arithmetic properties it also checks the
  concrete signed result independently. The sampled value stays with the
  assertion, so the analysis cannot assume it is a constant.
- **Locality:** the input is Rust's actual worker representation. Translate
  `let` aliases into shared slots, branch results into block parameters
  and closures into lifted functions with ordered captures. Verify the
  returned blocks, including every ownership action, and the precise
  classification site in both the local and whole-program reports. The
  checks include transitive publication, multiple aliases, resetting an
  owner, scalar projections, work limits and result provenance. Explicit
  joins without a back edge, expression nesting and comparisons of the
  original data structures retain named Fai counterparts.
- **Storage:** send full types, row tails, field order and work limits.
  Check release and comparison layouts separately. Classifying an array
  starts with its complete element type; sending an existing leaf marker
  would make the child-scan test circular.
- **Unification:** send the actual generated types with their shared
  variable IDs. The Fai solver instantiates both operands together, then
  reifies both answers with a single renaming. Each reverse equation gets
  a fresh solver. The [reader](../scripts/bootstrap_solver.py) independently
  solves the equations by substitution and checks every accepted type and
  rejection. It also checks canonical numbering across field permutations,
  repeated rendering and reification, and row offsets in first-use order.
  With seed 42, only three of the 256 independent type pairs in the
  successful-unification property have a solution. `TypeLawTests` also
  constructs pairs with a known nested solution on every trial. A second
  generator introduces an alias through which the occurs check must reject
  a cycle. Both laws check both directions.
- **Literals:** preserve all input bytes, including tabs, newlines and
  malformed quoted text. The original assertions check signed words and
  UTF-8 byte vectors. For the arbitrary malformed-input property, a complete
  decoding or a reported error satisfies the termination check. Recovery
  strings can differ.

For tests that directly require private intrinsics, a separately compiled
[fixture driver](fixtures/intrinsics/) contains the reviewed programs as
literals. It checks the SDK sources and takes no source text from the test.
The harness checks both the original and relocated source hashes. An
independent adapter test also emits the Fai-generated ARM64 COFF request
for the Rust object-reader assertion.
The same test executable has a separate, literal set of twelve visibility
fixtures. It checks synthetic library and user origins in memory. The host
matches hashes of both source files before and after relocating the library
module names, maps each primary range back to the original UTF-8 bytes and
compares the code, severity and message. The Rust assertion then receives
the measured diagnostics. No disk source or display path obtains this role.

The comparison retains several kinds of evidence:

- Query replies preserve variable sharing, local binders, effects, borrow
  masks, escape requirements, range facts and calling conventions. Where the
  Rust test consumes a supported typed reply, its original assertion runs
  again with the Fai answer. Each receipt binds the answer to the input and
  test, including repeated queries and multi-program assertions.
- Lowering comparisons reconstruct expression graphs from the Rust worker
  format and from Fai registers. They retain evaluation order, shared values,
  captured variables and exact literal bits. The ownership comparison separately
  checks field representations, parameter loans, cursor provenance, storage
  tokens and control transfers. The Rust verifier checks the projected paths.
- First-class result tests follow the emitted wrapper from its argument loads
  to its return. Distinct input and return words expose reordered fields,
  repeated conversions and early releases. Both possible `Result` tags are
  checked, including the tag a constant producer never returns.
- Recursive list tests compare the full sequence of projections, arithmetic,
  owner transfers and destination links on every branch, including the
  unreachable fallthrough. The order of linked cells and the choice of cell
  to recycle are checked separately.
- The [mutual recursion comparison](../scripts/bootstrap_mutual.py) checks
  each original input with loop lowering enabled and disabled. Reconstruct
  the complete combined entry from the separate machine blocks, including
  every argument, rebased branch, literal and first-class bridge. Rust's
  shared-slot assertions remain in Rust. `loopTransfers` checks their
  equivalent in Fai, where each member has its own typed block parameters.
- Three Rust tests deliberately bypass ordinary rejection. The independent
  [test driver](../compiler/tests/RejectedLoweringTests.fai) checks each
  refusal, then compares its resolved body with a valid control differing
  at one site. The controls supply types only in this test program.
  An overflowing expression or pattern must retain its own error node and
  fail lowering. The incomplete Boolean match must return seven for `true`
  and trap on `false`. The original Rust assertion reads the emitted trap.
- The lexer, layout and parser properties export their generated inputs for
  comparison of complete token, tree, diagnostic and formatting observations.
  Clean formatter cases also supply Fai output to the original golden,
  round-trip and idempotence assertions. The record generator visits its
  generated set in descending order during capture and replay so that Rust's
  randomized set order cannot change the input between processes.
- Executable comparisons retain output and measured allocation counters.
  Both ordinary bounds faults and deliberately checked bounds proofs are
  exercised. A failed proof cannot count as an expected bounds fault.
- Instruction comparisons use Cranelift's verified function text from
  `fai-clif-adapter --inspect-ir`. Inspection emits the same object as the
  ordinary request. The Rust assertion sees the original text, including
  private entries, wrappers and differences in instruction selection.
- The Rust incremental verifier records each revision's complete ordered
  source group. A warm Fai session and a new process with private storage
  handle each revision. The next unchanged read must run zero queries.
  The Rust verifier compares both observations at the original assertion
  alongside its own query. The comparison includes source membership and
  positions, syntax, inference and diagnostics. Backend cases also check
  per-definition ownership, generated functions, cached JIT units and
  actual native object bytes. The two locality cases additionally compare
  local and whole-program provenance. This tests agreement between each
  compiler's incremental and clean answers; their internal representations
  can differ.
- The reuse tests receive execution counters. For `perceus_space` and
  the user-source cases of `perceus_storage`, the adapter's test binary
  invokes a checked `Int -> Int` export in a fresh process. It counts live
  objects, allocations, buffer copies, bytes and retained backing, then
  checks the final drop and thread exit. The original Rust assertions
  compare short and long runs. The native allocator-only and privileged
  HTTP storage tests run separately in the Rust suite.

[`test-coverage.tsv`](test-coverage.tsv) records each selected Rust test's
result and the observations checked. `observed` covers the listed facts;
the `rust-query-assertions`, `rust-assertions` and `rust-ir-assertions` labels
identify actual assertion replay. `partial` means that a weaker fact, such
as arity or argument layout, could be compared. `different` retains a failed
comparison, including an intentional representation difference. `unavailable`
includes fixtures requiring a synthetic privileged source. `counterpart`
identifies a separately implemented Fai test. `worker` identifies an isolated
test entry exercised through a checked set of parent tests. Unmapped tests
block qualification. Every partial, differing or unavailable case also
requires an executed Fai counterpart.

`control:MODE` records a second successful run of the same Rust assertion
on identical sources. The ordinary outcome stays in its original category.
For example, with permanent data enabled the initial record literal needs
no allocation and both the unique and shared cases allocate the updated
record. With `no-static`, the unique input updates in place and the shared
case allocates one more cell. The same check covers a three-field constructor
rebuilt after an unrelated two-field list prefix. Folding nested literal
lists uses zero runtime cells with static data enabled. `no-static` restores
the seven list cells required by the Rust guard's positive peak, independent
of iteration count. `no-tokens` exercises the compact constructor without a
caller-supplied reuse token. `no-borrow` exercises a projected field whose
parent otherwise stays borrowed.

The [difference checks](../scripts/bootstrap_differences.py) retain the owned
definition and the native batch for each reviewed code difference. The archive
reader rechecks their digests and verifies the reason for the disagreement:

| Observation | What the Fai implementation checks |
|---|---|
| Nullary Float initializer | One call returns `f64` directly. There is no load or bit cast. |
| Array append and overwrite | Cranelift prints `store` without a suffix. The batch carries the word or `f64` operand type, byte offsets, bounds and ownership branches. |
| Three- and four-field constructors | A leading token supplies storage for the compact constructor. The `no-tokens` control reaches the original argument count. |
| Generic drops | Each discarded value has an immediate check followed by an atomic immortal-header check before the runtime release. |
| Tree search | The caller owns the root and the search borrows both descendants. No local root decrement is needed. |
| Single-buffer update | One layout test runs inside the loop and supplies the update. |
| Row division | The offset and integer use raw registers. The zero fault and signed division remain, and the original instruction predicate passes. |
| Parent and field lifetime | The parent is borrowed and only the escaping field is acquired. |
| Repeated sum | Both uses read the same unboxed result. The reference graph has an additional duplication. |
| Nested list duplication | Both versions link the outer cell first and build the same list. The Rust implementation recycles the outer cell; Fai recycles the inner one. |
| Mapped array length | The Fai loop takes and restores one slot on every back edge. The result has the source length. `no-map-reuse` selects a fresh builder and reproduces the empty Rust preservation signature. |
| Mutual recursion containing a lambda | The saturated identity reduces to its argument before combining the two entries. `no-inline` keeps the closure and both calls, reproducing Rust's refusal to combine them. |

For a failed replay, the final observation must be the receipt of a measured
answer. `failure-sites.json` records the Rust source files, the original test,
and the line, column and predicate reported by the failing process. The archive
reader checks each location against the reviewed expression in that test.
This distinguishes two assertions that print the same IR on failure. A
different representation can also fail comparison while the Rust predicate
itself passes; that case has no panic location.

Review the generated `observations/coverage.tsv` against the checked-in
inventory whenever either compiler or its tests change. A change to the
inventory fails the check until reviewed. [`counterparts.tsv`](counterparts.tsv)
links individual Rust test names to named cases in `compiler/tests/`.
The reference run verifies the Rust identities; `suites` checks each linked
case against actual discovery and execution with the seed and each compiler.
The private compiler catalogue places one `Test.test` or `Test.property`
declaration with a literal name at the start of each case's own line.
Verification matches the name and declaration kind at the seed's exact line
and column and requires every such declaration to have run once. A Rust
property with a named counterpart must map to a `Test.property`. Both
declaration kinds appear as named tests in the public event protocol.
`seed-reports/` retains the original stdout and stderr per test source.
`seed.json` indexes those reports by source with a checksum and process
status. All roots must have the same package and test scope. Duplicate,
missing, focused, filtered or failed cases invalidate the comparison. Each
Fai compiler then runs the whole group in one invocation. File order, paths
and leaf ordinals must agree with the seed. A separate `full-discovery` run
on generation 2 must find every name and source location in the same order,
retain the same warnings and run no case. Its unit counts bound those of the
projected workers.
The archive checker recomputes these identities, assertion receipts and
control results from the saved reports. [`client-cases.txt`](client-cases.txt)
is the separate list of installed-client tests. Keep these counts separate
from the source-package tests and optional property runs.

### Checking what the counterpart tests detect

The [fault cases](faults/) pair specific implementation edits with the Fai
assertions expected to catch them. The selection comes from all `counterpart`
and `different` entries in the compiler inventory, the ownership integration
links, and the solver and literal comparisons above. A single assertion can
cover several Rust tests. A single fault can exercise several assertions.
The report counts each separately.

From a clean Linux x86-64 checkout, use the relocated compiler from the same
revision. The command without arguments checks the selection and each edit
site. The command with `--kit` runs the edits in a temporary source tree:

```sh
python3 -B scripts/bootstrap_sensitivity.py
python3 -B scripts/bootstrap_sensitivity.py --kit "$kit" --output target/bootstrap/sensitivity
python3 -B scripts/bootstrap_sensitivity.py --kit "$kit" --output target/bootstrap/sensitivity --verify
```

Only files under `compiler/src` in the temporary tree change. The test
sources, supervising compiler, adapter and SDK remain fixed. For each case
one session runs the unchanged code, the edited code twice and the exact
original again. Every version must compile. The test must pass, report the
same `FAI6009` assertion failure twice, and pass again. A property also needs
its seed, settings and counterexample. A crash, timeout or discovery error
cannot satisfy this check. The second failing request must reuse the query
results with zero executions. The two passing observations must agree.

`inputs.json` records the test links, implementation edits, tool identity
and source digests. Each numbered file retains the four worker results and
query counts. A separate, unchanged workspace resolves the expression keys
for every test and assertion into `locations.json`. The reader checks the
byte ranges against the source, including assertions in helper functions.
`summary.json` records the test and assertion lines for each numbered
observation. `--verify` checks these sites, results and checksums.
This is evidence for the specific edits in the catalogue. Other failures of
the same algorithm may still require additional tests.

### Native integration assertions

Some Rust tests construct arrays or other runtime values themselves and
pass them to a compiled function. Their assertions can examine pointer
identity, sharing, full-width numeric values, allocation counts and the
release of individual results. Comparing stdout alone would miss these checks.

The `cases` comparison also builds the opt-in `retained_images` test target.
It includes the original integration modules by path. For each selected test
one process uses the Rust compiler and records the exact source group,
standard-library digests, controls and exported function lookups. Generation 2
then checks the group and constructs the launcher and exported functions.
The harness validates their instruction batches, ownership and synthesized
loops. A second process links those images through the native adapter.
The original test supplies the actual inputs and runs its assertions on the
returned values. A program test instead invokes the image's entry and runtime
builder. Both processes have the same property seed.

The runner checks the ordered image requests, counts of each closure lookup,
and the digest of each linked image. Missing images, fallback to a different
implementation, changed test names and silent skips fail the comparison.
The allocation-control tests request the original image, a distinct image
with one mechanism disabled, and the original image again. The verifier
checks the order, identical sources and the exact restored image. Separate
Fai query tests exercise invalidation when the compiler settings change.
Other direct tests cover captured interface methods, array callback order,
wide constructor tags, full-width fields, borrowed text and binary search.
Rust's scalar replacement control disables both aggregate splitting and
register Result returns. The corresponding Fai mode is `no-scalar-replacement`.
Two allocation assertions also run with `no-static`. The default image
materializes a literal tuple in read-only data, saving one allocation on the
selected branch. An array of two permanent records instead needs two fresh
records during an update. The tests check the values and final release before
asserting the original allocation counts. The report retains the exact
default failures, checks the literal alignment, immortal header and tagged
fields, and requires both original assertions to pass with dynamic data.
The test names and source bytes remain
identical across these runs.
The [test inventory](retained-cases.txt) is separate from the internal query,
instruction and allocation reports. The installed language-server assertions
use the same editor requests as the ordinary in-process tests, transported over
the relocated client's `fai lsp` stdio endpoint. Each session must exit cleanly.

### Perceus coverage

The Linux comparison lists both `retained_images` and `integration_inventory`
with libtest. Together they must include every integration module under
`crates/fai-tests/tests`, each in exactly one binary. This includes cases
expanded by Rust macros and property tests. The original `fai-core`, `fai-rc`
and `fai-codegen` library tests are counted in the separate compiler inventory.
Driver tests imported by the image harness retain their `fai-driver` names
and are excluded from the integration subtotal. Three package-import tests
use the same pair of identically named dependency modules in the linker,
closure lookup and worker. Each worker initializer and the two distinct
call sites are checked against the owning packages.
The runtime is shared with the reference; its internal allocator, scheduler
and reference-counting tests stay on the shared implementation.

`observations/perceus/coverage.tsv` records the evidence for every integration
name. The four suites `owned_maps`, `perceus_space`, `perceus_storage` and
`reuse` require direct comparisons on every test. Original allocation assertions
remain visible even when a controlled build explains the difference. The
runner also checks closure capture, mutual recursion, arrays, strings, field
ownership, resources, task transfer, HTTP lifetime, SQL cursor aliases and
repeated binary-tree, map and sort workloads. Current and peak RSS are read by
the original parent process before and after work. These figures include the
host allocator and executable, separately from runtime allocation counters.

- **Linked executables and workers.** Each input records its transport. The
  executable comes from the candidate's ordered PIC batches and SDK. The
  original test copies and runs the exact linked bytes. A worker receives
  serialized non-PIC instructions. Borrow-mask tests decode the entry symbol
  and compare it with the ownership graph. Array-release and tree-cursor checks
  inspect the actual worker instructions. A test that expects a runtime trap
  must supply its child process receipt. Each child has a checked set of
  distinct parent inputs.
- **Inline contracts.** The isolated [fixture compiler](fixtures/memory/)
  selects contracts per authenticated library module, preserving their
  lexical scope. The ordinary compiler still filters them out of programs.
  A separate launcher must call the expected harness for every selected
  file, ordinal and kind. Rust supplies each original seed, count and size.
  Each invocation checks the returned status and live object and byte deltas.
  The full corpus also accounts for files containing no contracts.
- **Private fixtures.** The [approved suffixes](fixtures/memory/extensions.tsv)
  identify exact additions to authenticated SDK bytes. The fixture compiler
  has those additions compiled in. No ordinary disk path can act as an SDK
  source. Loopback tests use a fresh network namespace to keep ports stable;
  paired TLS programs use the same throwaway certificate generated by the test.
- **Object readers.** The original assertions inspect complete ELF objects.
  A token-taking constructor also runs with `no-tokens`. The comparison keeps
  the failing source expressions and independently checks the direct entry,
  uniform wrapper, descriptors, field offsets, argument ownership and calls.
  Four embedded byte-class readers check the actual scalar and vector tables.
- **Cold caches.** Every build starts a fresh process. The comparison checks
  the cache contents and the bytes of the forwarding caller. The reference's
  literal and its named alias fold to identical code in Fai. An additional
  edit in each direction changes the callee's token convention, requiring
  the caller to be regenerated and to agree with an independent build.

The [additional counterparts](perceus-counterparts.tsv) identify private Rust
assertions, differing object predicates and allocation controls. Private
assertions run first on Rust; the Fai suites exercise their corresponding
invariants. [Reviewed exclusions](perceus-review.tsv) pin the count and digest
of the sorted remaining test names within each target, with the reason for
each exclusion. Adding or renaming a test requires a new classification.
The inventory is a partition of the integration tests; it includes some
checks outside memory management. Its totals cannot be added to the other
test inventories.

## Optimization coverage

This table ties the mechanisms in the reference implementation to the independent
observations required when moving them to Fai. Test names refer to integration
targets in [`crates/fai-tests/tests`](../crates/fai-tests/tests/).

| Mechanism | Reference code | Observable checks |
|---|---|---|
| Signature cutoff, local inference and work bounds | `fai-resolve/scc`, `fai-types/infer` | `perf_guards`, `type_queries`, `local_inference` |
| Primitive and helper inlining, composition | `fai-core/inline`, `helper_inline`, `simplify` | `primitive_forwarding`, `backend_incremental`, `initializer_order` |
| Closure placement and direct calls | `fai-rc/escape`, `fai-codegen/emit` | `closure_escape`, `uniform_int_callbacks`, `forcing_effects` |
| Tail loops, destination passing and recursion groups | `fai-rc/trmc`, `mutual` | `std_stack_safety`, `mutual_reuse`, `spread_self_tail` in `backend_incremental` |
| Ownership, early drop and borrowing | `fai-rc/borrow`, `borrow_slots`, `verify` | `borrowed_buffer_scans`, `consume_fields`, `perceus_space` |
| Reset, reuse and forwarding | `fai-rc/reuse_sig`, `forward` | `UniqueList` and `SharedList` controls, `reuse`, `persistent_cache` |
| Fusion, generated loops and unique array updates | `fai-core/fuse`, `fai-codegen/array_loop` | `Fusion` control, `fusion_safety`, `owned_maps`, `generated_loop_facts` |
| Register layouts, unboxing, scalar replacement | `fai-core/abi`, `fai-rc/sroa` | `Scalars` control, `float_layout`, `integer_state_returns` |
| Niche options and direct result returns | `fai-core/niche`, `abi` | `generic_options`, `direct_result_returns`, `native_result_returns` |
| Bounds and layout proofs | `fai-rc/bounds_sig`, `data_shapes` | `bounds_safety`, `compact_data`, `generated_loop_facts` |
| Dictionary and constructor reduction | `fai-core/choices`, `fai-rc/local_cells` | `interface_choices`, `local_constructors`, `demanded_results` |
| String and buffer reuse | `fai-core/reassoc`, `fai-codegen/string_loop` | `string_append`, `string_indices`, `perceus_storage` |
| Parallel emission, shared publication and warm sessions | `fai-driver/backend`, `fai-runtime/scheduler` | `concurrent_arrays`, `session_concurrency`, `backend_incremental` |

Run the tooling tests without building Rust:

```sh
python3 -m unittest discover -s scripts/tests -p 'test_bootstrap*.py'
```
