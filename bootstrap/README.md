# Compiler development tools

The [implementation guide](../docs/BOOTSTRAPPING.md) defines what to verify.
The `compiler` package includes its [pinned tooling sources](../compiler/vendor.json)
for offline builds. An existing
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
with one private compiler. Both use the installed kit and work without Cargo.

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
[the build guide](../docs/BOOTSTRAPPING.md#where-each-part-runs) for the
build dependencies of each component.

## Choosing an optimization test

Start with [OptimizationControlTests](../compiler/tests/OptimizationControlTests.fai).
There is a named case for each of the settings in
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
| Can a unary suspension share the constructor cell? | `SuspensionTests`, `MemoryAnalysisTests`, `OptimizationControlTests` | `Suspensions`, `PullSourceTests`, `OrderTests`, `LifetimeTests` |
| Can a map move its elements? Can stages interleave? | `SlotTransferTests`, `ProductStoreTests`, `PipelineTests`, `ModuleFusionTests`, `IterationTests` | `MapOwnerTests`, `OrderTests`, `LifetimeTests` |
| Can a loop omit a bounds, ownership or layout check? | `IndexProofTests`, `ArrayBoundsTests`, `ArrayElementTests`, `NestedArrayTests`, `ArrayUpdateTests`, `BufferLoopTests`, `ArrayLayoutTests`, `NativeArrayTests` | `FixedSpaceTests`, `BufferSpaceTests`, `IntegerBufferTests` |
| How do arguments, results and fields travel? | `SpreadTests`, `StateLayoutTests`, `SumLayoutTests`, `OwnedReturnTests`, `ResourceLayoutTests`, `ParameterizedResultTests`, `ParameterizedResultEditTests`, `ConstructorLayoutTests`, `IntegerBoxTests` | `MapOwnerTests`, `RebuildTests`, `PerceusTests`, `LifetimeTests` |
| Can a direct call lend its result without extending the source lifetime? | `BorrowResultTests`, `BorrowResultEditTests`, `BorrowSlotTests`, `ResetTests` | `BorrowedResults`, `FieldReaderTests`, `LifetimeTests` |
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
python3 -B scripts/bootstrap_costs.py --kit "$kit" --control no-suspensions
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

## Native SDK

`scripts/compiler.py ensure` exports the current checkout's runtime archive,
ordered linker flags, native libraries and embedded standard sources. The
compiler and runtime have independent identities. `runtime-abi.json` describes
machine word size, layout offsets and header masks from `fai-runtime`.
The [Fai SDK exporter](../compiler/sdk/) reads these words directly through
the archive's `fai_runtime_layout_v1` C ABI. It checks assertion and counter
settings and preserves Cargo's native link order. Run its named tests with
`python3 scripts/host_tools.py sdk --fai "$FAI_BOOTSTRAP_TEST_CLIENT" --test`.
The build checks the ABI, host, profile, manifest digest and every SDK file
before installing the compiler. Keep `bin/`, `libexec/`, `candidate.json`
and `sdk/` together when moving the installation.

## Native client qualification

For a hosted check of all six [release targets](../scripts/release-targets.json),
use the [build-only Release workflow](../docs/RELEASING.md). It builds and
checks the actual release archives without creating a tag or publishing them.

For a local assertion-enabled comparison, run `python3 scripts/qualify_compiler.py
native --target TARGET` on each host at the same commit. Collect the resulting
`target/bootstrap/reports/native-*.json` files from Linux and Windows on x86-64
and ARM64 and macOS on Apple Silicon in an empty directory. Run `python3
scripts/qualify_compiler.py reports DIRECTORY` at that commit. The five reports
must agree on compiler signatures, local types, reachable definitions, typed IR,
representations and ownership, down to the block count. Object bytes and linked
executables are compared between builds on each host. Intel macOS also supports
an individual `native` run.

## Compiler self-build

Use a clean Linux x86-64 checkout with GNU `cc`/`ld`, `ldd`, `strace`
and Bubblewrap with user namespaces enabled:

```sh
python3 scripts/compiler.py fetch-producer
python3 scripts/qualify_compiler.py isolated
```

The published Fai installation builds generation 1. That executable builds
generation 2, which must reproduce itself as generation 3. Each rebuild receives a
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

The command also edits a diagnostic and an instruction in separate copies of
the source, then checks which objects and answers change. The raw evidence
stays under `target/bootstrap/`. Keep a failed run for inspection, verify
the producer and retry in a fresh directory.

## Timing implementation edits

Run the [compiler benchmark](../docs/BENCHMARK.md#self-hosted-compiler)
to time diagnostics, tests and builds across edits and repairs. Run it
on the revision that produced the installation.

## Checking compiler coverage

Run `fai test` for the compiler and native ownership suites. The
[CI runner](../scripts/compiler_tests.py) also compares the reported tests
with their declarations, checks worker results and runs independent native
programs. See [the ownership and allocation tests](../compiler/perceus/README.md)
for building the measurement executable.

### Checking which faults the tests detect

The [fault cases](faults/) pair specific implementation edits with the Fai
assertions expected to catch them. The [reviewed list](fault-cases.tsv)
identifies every required Fai case by module, kind and title. Keep it sorted
by module and title. Each listed case must have exactly one edit and the
corresponding test or property declaration. A single edit can exercise
several cases. The report counts distinct changed sources separately.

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
original again. The filter selects one named case. Its excluded count must
cover the other cases in the selected files and all supplied inline contracts,
including those in vendored library sources. Every version must compile.
The test must pass, report the same `FAI6009` assertion failure twice, and
pass again. A property also needs
its seed, settings and counterexample. A crash, timeout or discovery error
cannot satisfy this check. The second failing request must reuse the query
results with zero executions. The two passing observations must agree.

`inputs.json` records the selected cases, implementation edits, tool identity
and source digests. Each numbered file retains the four worker results and
query counts. A separate, unchanged workspace resolves the expression keys
for every test and assertion into `locations.json`. The reader checks the
byte ranges against the source, including assertions in helper functions.
`summary.json` records the test and assertion lines for each numbered
observation. `--verify` checks these sites, results and checksums.
This is evidence for the specific edits in the catalogue. Other failures of
the same algorithm may still require additional tests.

The [archive](https://github.com/Krzysztof-Cieslak/fai-old) preserves the
[original comparison commands](https://github.com/Krzysztof-Cieslak/fai-old/blob/0075b33b5725de679e6591b7d5aba711d0ebabf8/bootstrap/README.md),
[test inventories](https://github.com/Krzysztof-Cieslak/fai-old/tree/0251d3f4a7010ca4dd35611c7898a506656c0069/bootstrap)
and [release audit](https://github.com/Krzysztof-Cieslak/fai-old/blob/0251d3f4a7010ca4dd35611c7898a506656c0069/bootstrap/RELEASE_COMPARISON.md).

## Testing the Python tools

To test the build helpers and their handling of malformed or incomplete
reports, use Python's test runner:

```sh
python3 -m unittest discover -s scripts/tests
```
