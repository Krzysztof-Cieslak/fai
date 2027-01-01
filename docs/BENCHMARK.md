# Benchmarking

## Self-hosted compiler

The manual [Benchmarks workflow](../.github/workflows/bench.yml) measures
edits to the Fai compiler on Linux x86-64. It records unchanged reads,
diagnostic failures and repairs, selected tests and compiler builds, including
the effects of editing an instruction. Download `benchmark-results` for the
observations and machine description. Each measurement uses a disposable
checkout. The same run also exercises the [allocation controls](../scripts/bootstrap_costs.py).
Run it locally from a clean commit with an assertion-enabled compiler:

```sh
python3 scripts/compiler.py fetch-producer
fai=$(python3 scripts/compiler.py ensure --profile ci)
python3 scripts/qualify_compiler.py benchmark --fai "$fai" --output target/observations
```

Use a fresh output path. [Routine CI](../scripts/compiler_tests.py) checks
operation counts, storage, ownership, and incremental invalidation. Wall-clock
times are informational.

## Running native comparisons with the self-hosted compiler

The [Fai runner](../benchmarks/bin/Bench.fai) drives the installed Fai
compiler as a subprocess during setup. `scripts/benchmark.py` stages the
runner with its fixtures. Use `--out PATH` to retain a standalone executable.
Select the `bin/fai` inside a complete release installation. Its `build-info`
and SDK must agree, and timing and process-memory measurements require
debug assertions and allocation counters to be off.

```sh
export FAI_BENCH_COMPILER=/absolute/path/to/kit/bin/fai
python3 scripts/benchmark.py algorithms_aot_warm --module Fib
python3 scripts/benchmark.py algorithms_aot fib
python3 scripts/benchmark.py algorithms_mem --module MemoryList --input 4096
python3 scripts/benchmark.py sort_patterns
python3 scripts/benchmark.py tree_lookup
python3 scripts/benchmark.py test_loop --samples 5
```

Use `--test` after the suite name for a correctness run.
The native tests can also use `FAI_BOOTSTRAP_TEST_CLIENT` from CI. They compare
the results of the installed JIT and AOT paths with independent reference
answers, including the tree shape, individual lookups and sort distributions.
`algorithms_jit` measures the end-to-end `fai run` command, including compilation
and the isolated worker. Keep these numbers separate from warm native timings.

For the [complete checkpoint](PERFORMANCE_REPORTS.md#run-a-fresh-main-checkpoint),
`scripts/performance.py` builds the exact release installation from the measured
revision. It validates the emitted executable and SDK identities and renders the
three reports. The optional `comparison` input on the manual workflow runs the
same checks with pinned OCaml and no publication.

## What each suite measures

| Suite | Measurement |
|---|---|
| `algorithms_aot_warm` | Repeated invocations in persistent native workers. Setup, compilation and process startup happen before measurement. |
| `algorithms_aot` | End-to-end execution of one prebuilt native program per workload and language, including process startup and exit. |
| `algorithms_mem` | Current and peak RSS of each native peer on Linux, measured externally before and after work. |
| `algorithms_jit` | A complete isolated `fai run` command, including compilation, using the registered smaller input. |
| `sort_patterns` | Construction, sorting and a position-sensitive checksum on ascending, descending, shuffled, equal, four-key and partially sorted inputs. |
| `tree_lookup` | Native workers that either build a tree for each request or hold one tree across queries. Includes separate map-library alternatives. |
| `concurrency` | Fai scheduler, task, channel, random contention, TCP/UDP loopback and HTTP/1.1 keep-alive workloads. |
| `test_loop` | A cold workspace or repeated edits to a synthetic package with one focused or whole-project test request per edit. |

The `http_keep_alive` cases compile one server/client program and run it with
one worker, four workers and the inherited `FAI_WORKERS` setting (by default,
the host's available parallelism). Each of 64 clients makes 192 sequential
requests over its own connection, alternating GET, fixed-length POST and
chunked POST. Every reply must match its expected status, headers and body,
including when TCP splits it across reads. The measured time includes both
sides of all 12,288 exchanges, connection setup and shutdown. Use
`python3 scripts/benchmark.py concurrency --test` for a correctness run.
For server-only throughput, run the load generator in a separate process
on disjoint CPUs and record the workload, client CPU and server CPU separately.

`test_loop` owns a separate daemon process for each workspace. This keeps the
daemon alive when a measured client exits under Windows Job supervision.
Cold timings include starting a fresh daemon and the first `fai test`. Warm
timings include the edit and one client round trip after warm-up. The runner
checks the daemon's build and process identity, rejects local fallback and
checks the selected contract count. Verification and shutdown are untimed.

Use `python3 scripts/benchmark.py SUITE` with a name from the table.
`python3 scripts/benchmark.py test_loop --test` runs one small sample of
each edit scenario. The edit benchmark emits JSON records with elapsed
nanoseconds. The installed `FAI_BENCH_COMPILER` supplies the client, compiler
and SDK. `FAI_BENCH_OCAMLOPT` selects an explicit OCaml toolchain. Local
checks can omit OCaml if the default `ocamlopt` is absent; an explicit selection
must work. Full checkpoints require **OCaml 5.5.1 with Flambda and `-O3`**.
The Rust peers use the pinned toolchain with optimization level 3, debug
assertions and overflow checks disabled. The runner reads their sources
from the Git revision in [`rust.json`](../benchmarks/peers/rust.json) and
verifies every SHA-256 digest before compilation in a temporary directory.
Use a full checkout, fetch that revision explicitly for a shallow clone, or
set `FAI_BENCH_RUST_SOURCE` to a local extraction of the pinned tree. The
runner never fetches a missing Git object. Cargo needs the dependencies
in the [peer lock](../benchmarks/peers/Cargo.lock.in) and `nm` must be
available to inspect the resulting programs.
Process RSS needs Linux `/proc`. Use Linux or macOS for `algorithms_aot`,
`sort_patterns`, `tree_lookup` and `concurrency`. The complete checkpoint
targets Linux x86-64.

Use these commands to validate each peer on the larger inputs before
collecting timings:

```sh
python3 scripts/benchmark.py algorithms_aot_warm --test --size large
python3 scripts/benchmark.py algorithms_aot_warm --test --components --size large
python3 scripts/benchmark.py algorithms_mem --test --size large --repeats 1
```

### Validation and CI

`python3 scripts/benchmark.py --test` runs the named Fai tests on each
platform. On Linux, `python3 scripts/benchmark.py --integration` also
checks the installed JIT, AOT and persistent workers against the reference
answers. It restores the pinned external library, runs its independent
tests, then reuses its release archive across the [named execution
tests](../benchmarks/integration/). Each case links its own executables.
An explicit OCaml selection must also pass the structural and evaluation
order checks. Tests verify generated source, the workload registry,
negative controls, persistent worker protocols, memory observation boundaries,
and rejection of incomplete, inconsistent or corrupt reports. The Rust and
OCaml peers compile outside the timed region. Every timed executable must
exit successfully and each warm batch must have the expected checksum.

CI also runs the [Fai compiler suite](../compiler/tests/), its
[ownership workloads](../compiler/perceus/README.md), comparisons against
fresh incremental evaluation, and the [runtime retention
tests](../crates/fai-runtime/tests/storage_retention.rs). Shared-runner
wall-clock timings are informational. The optional Benchmarks workflow
executes either compiler edit checks or a complete native checkpoint.

### Allocation evidence

The [allocation experiments](../benchmarks/fixtures/allocation/)
use identical sources, argument lists, compiler, adapter and instrumented
SDK on both sides. Each pair changes one private driver option:

| Workload | Disabled setting | Observation |
|---|---|---|
| `UniqueList` | `no-reuse` | Repeatedly rebuild a uniquely owned list. |
| `SharedList` | `no-reuse` | Also consume the initial list after rebuilding it. |
| `Fusion` | `no-fusion` | Map and sum a range, varying the number of elements. |
| `Scalars` | `no-spread` | Carry and return a pair of Floats through a loop. |

To run just these comparisons from a clean Linux x86-64 checkout, use a
fresh output directory. The following commands need the native build
tools and the pinned Fai producer. The other languages' peers are optional
for these Fai-only measurements.

```sh
python3 scripts/compiler.py fetch-producer
out="$PWD/target/allocation-evidence"
mkdir -p "$out"
mkdir "$out/observations"
export CARGO_TARGET_DIR="$out/build"
python3 scripts/performance_build.py "$out/tools" prepare timing
python3 scripts/benchmark.py --fai "$out/tools/timing/kit/bin/fai" --out "$out/performance-report"
python3 scripts/performance_build.py "$out/tools" prepare allocation
FAI_BENCH_ARTIFACT_DIR="$out/observations" python3 scripts/performance_build.py \
    "$out/tools" allocations "$out/performance-report" > "$out/results.tsv"
```

[`performance_build.py`](../scripts/performance_build.py) verifies the
runtime against the release SDK before measuring. The output includes
the generated workloads, native instruction batches, retained executable
hashes and accounting windows. The program decodes arguments before
`fai_benchmark_begin` and prints the answer after `fai_benchmark_end`. It
must return the expected checksum and release its workload owners.
`fai-object-storage-v1` counts Fai objects and backing allocations. Process
RSS covers additional storage, including allocator policy and OS page rounding.
These measures answer different questions.

### Interpreting the comparisons

For repeated native computation use the warm comparison. The driver sends
`run` and `floor` requests at the same batch size to each worker, verifies
the complete replies, and reports a median of pass medians per invocation.
Each floor uses the same executable with the workload omitted. Report the
floor directly. A pair with an overhead fraction of at least 10% is
ineligible for a warm timing ratio. End-to-end timings have a separate table.

For process footprint use the memory curves. Each child pauses after setup,
accepts a request and pauses again after consuming the result. The parent
reads `/proc/PID/status` at both points. Keep current RSS separate from
the high-water mark. Do not force collection, trim allocator caches or
subtract startup RSS. Footprint comparisons retain the exact-binary floors
and allow pairs with high floor shares.

The [workload library](../benchmarks/src/) defines a
contract and independent reference answer for each case. The harness builds
one statically selected native program per side. Comparisons check the
actual executable hashes, workload versions, measured inputs and toolchains.
Shared algorithms and standard-library workloads have distinct report
sections. See [Generated performance trackers](PERFORMANCE_REPORTS.md)
for the full measurement matrix, coverage rules and report publication.

## Attribution contract: `isolated-aot-v2`

Every current cross-language peer contains one statically selected workload.
Rust workloads and their worker protocol come from an immutable
[reference library](https://github.com/Krzysztof-Cieslak/fai/tree/e9a72822f041ba6303ea6e3c25dab95c304f58fe/crates/fai-bench-workloads).
The builder links no compiler/test library,
checks the resulting symbol table for compiler/Salsa registrations, and records
the actual compiler command, configuration, source and executable hashes. OCaml
peers contain only the selected fixture declarations and their explicit support
dependencies. Fai retains one native executable per workload.

[`workloads.json`](../benchmarks/workloads.json) fixes each workload's source version,
comparison eligibility and representation notes **before measurement**. Matched
kernels use the same algorithm, logical data, construction phases and traversal
order; compiler transformations may still eliminate allocations or choose
different physical layouts. Native string storage, scalar scanning and reclamation
remain implementation costs. Application comparisons retain different library
sorts or hash-table algorithms. Their absolute measurements remain useful, but cannot
enter a compiler-kernel ratio merely because their output checksum agrees.
Changes to workload algorithms, data construction, or sharing require a new
contract version and matching structural/answer checks. Current artifact content
identities use BLAKE3; historical SHA-256 manifests retain their original scheme.

Generated tracker bodies give **Shared algorithms** and **Standard-library workloads**
independent sections and tables. Runtime kernel summaries and rankings cover only
qualified kernels; applications have their own absolute warm and end-to-end
timings. Each memory category has its own ratios, averages, p90, coverage,
post-workload residency and input axes. The reports do not blend their ratios
into an all-case average. The application label records comparison scope; claims
of idiomatic language usage require reviewing the individual source choices.

The reader-facing labels retain the `matched-kernel`/`application` tags in raw
records. Overview tables show the largest registered input (and the lowest
repetition count for RSS), while summaries use all inputs. Full input curves,
overhead, startup/shutdown, residency and environment information are expandable.
Readable names link to measured source; detailed tables keep source identifiers.
Time and memory units are formatted for reading, with ratios computed before
rounding. A short note explains omitted time ratios in place of a status column.

### Source-matched workload contracts

The main suite uses the following contracts. `catalog.json` retains their versions,
validation inputs and **separate Fai/Rust and Fai/OCaml notes** in every checkpoint.
“Matched” describes logical work; it does not imply identical machine code,
allocation counts, runtime headers or garbage-collection behavior.

| Workload | Shared work and remaining costs |
|---|---|
| `MergeSort` | Fisher–Yates shuffled permutation; stable bottom-up merges through two full-size arrays, zero-initialized scratch, cached run heads, and a position-weighted checksum. |
| `QuickSort` | Identical scrambled array; Lomuto partition, smaller-side-first recursion, and a position-weighted checksum. |
| `ListSort` | Shuffled array converted to a linked list; stable adjacent-run merges. Up to 32 elements stay linked; larger inputs use two buffers and reconstruct a linked result. Fai calls `List.sortBy`; peers implement that algorithm. |
| `WordCount` | Materialize the decimal-word array, join it, materialize the split array, then consume scalar lengths through a whole-array boundary. Completed input phases have no later uses. Native joining/splitting/reservation and reclamation remain visible. |
| `StringBuild` | Start with `"0"`, append `"ab"` repeatedly without final-size reservation, then count Unicode scalars. Native buffer growth and OCaml's final `Buffer.contents` copy remain visible. |
| `StringSlice` | Incrementally build the base, materialize 200 half-length prefixes in an array, then consume their scalar lengths. Rust borrows, Fai chooses views/copies, OCaml copies; all retain the prefix collection. |
| `ExprEval` | Construct linked tokens back-to-front, consume them with recursive descent, then evaluate the AST left-first using linked work/value stacks. The original token root is not retained through evaluation. |
| `JsonSerialize` | Build the same balanced tree with linked children and shared literal keys, then consume it into one unreserved string builder. Native ADT layouts and freezing/reclamation remain visible. |
| `Fannkuch` | Linked permutations and result collections; construct groups left-to-right before concatenation, then consume permutations using the same prefix-reversal idiom. Compiler fusion and uniqueness-based reuse are allowed. |
| `OptionTreeFind` | The same four-field binary nodes, midpoint/left/right insertion order, 1,000 keys and half-hit query sequence. |
| `InterfaceDispatch` | Choose among three immutable one-method dictionaries, then invoke the selected method. Every compiler may devirtualize known choices. |
| `MemoryUtf8`, `TailBuildUnicode` | Incrementally append the same nine-byte/four-scalar chunks without final-size reservation, then count scalars. Both use the matched-builder policy, including native freezing/copying costs. |

The seven main hash workloads (`DictHistogram`, `SetDedup`, `GameOfLife`,
`FibMemo`, `UnionFind`, `OptionPath`, `GraphBFS`) and the `MemoryHistogram`/
`MemorySet` cardinality fixtures remain **application comparisons**. Their tables
start empty, without reserving from the number of insertion attempts. Fai uses
structural hashing, linear probing and separate entry cells; Rust uses seeded
SwissTable with inline entries; OCaml uses chained buckets. Minimum capacity,
growth, iteration order and lifetime policy remain native. Histogram updates
use one entry lookup in Fai/Rust, versus lookup then replacement in OCaml.
`DictHistogram`, `SetDedup` and `GameOfLife` use public hash folds whose
entries qualify for direct bucket traversal. To measure list elimination
separately, the private `no-hash-list-fold` control keeps explicit `toList`
inputs materialized while leaving public hash folds and ordinary list folds
unchanged. [HashEnumerations](../bootstrap/fixtures/qualification/HashEnumerations.fai)
runs four folds over 4,097 keys for 16 rounds. Both builds must specialize
all four callbacks. The control builds four list links and two dictionary
pairs per key per round, a difference of 393,312 allocations.

`GraphBFS` uses linked three-edge adjacency and linked frontiers everywhere:
look up one node, visit its neighbors in order, test membership before insertion,
and prepend each new frontier node. It does not stage every adjacency lookup
before visitation. The private `no-ordered-list-fold` control isolates the
known `visit` step over each adjacency list. `no-partial-list-fold` keeps
that step optimized and sends `expand g` through the shared fold over each
frontier. At 30,000 nodes this gives 90,000 calls to `visit` and 30,000 to
`expand`. The default passes `g` directly in the frontier loop. The
[ordered fold fixture](../bootstrap/fixtures/qualification/OrderedList.fai)
also checks strict evaluation and a Float accumulator over a retained list.
The [partial application fixture](../bootstrap/fixtures/qualification/PartialFold.fai)
checks the direct target, generic numeric values, row offsets and shared
inputs. Its 1,024 folds of 32 items must save at least 32,768 allocations
when the accumulator and saved argument are both concrete Floats.

The [immediate application fixture](../bootstrap/fixtures/qualification/ImmediateCalls.fai)
uses `no-direct-prefix` to isolate the completion of one partial call by
the next. The direct entry must save at least one tuple for each of 4,097
iterations. Both modes check the pipe input before the saved arguments and
the result of shared, delayed and concurrent calls.

`OptionPath` always has 100 keys and fuel 100; its size axis
counts queries rather than live data. The cardinality fixtures grow the number
of distinct keys and complement the fixed-key application loops.

Untimed worker validation covers empty/singleton inputs, decimal-width changes,
hash growth boundaries, the 32-element list-sort switch, and partial final merge
runs. It executes in separate processes before warmup and records raw answers
and executable hashes in `validation.json`; publication verifies those answers.
Sorting tests also compare complete input/output arrays across ascending,
descending, shuffled, equal, few-key and partial-run distributions, and check
that deleting the sort fails. The `sort_patterns` suite retains idiomatic native
library sorts across those distributions; `tree_lookup` retains the Rust BTreeMap
and OCaml Map alternatives. These broader cases complement the explicit kernels.

A corrected workload needs a new version and fresh measurements.
Historical sources and results retain their original contracts; only a fresh
pinned-main checkpoint can publish results for the revised matrix.

`WARMSTAT2` identifies the methodology, workload version and complete executable
set as well as raw batches/floors. Different versions or executable sets never
form a pair. The renderer suppresses unreviewed/application and floor-limited
kernel ratios. Earlier `WARMSTAT` and `MEMSTAT` observations remain
historical. Corrections to a peer or its packaging change the methodology.

The Rust tree peer allocates only internal nodes (`Option<Box<Node>>` children),
and persistent lists use an allocation-free empty value with one `Rc` per cons.
Their older boxed-leaf/boxed-empty versions must not be spliced into the new
`unallocated-leaves-v2` / `unallocated-empty-list-v2` results. Explicit sharing,
all required construction and the complete logical tree are still observed.


### Adding a workload

1. Add the Fai module to [`samples/algorithms/`](../samples/algorithms/) and
   a reference function in `ReferenceInt.fai` or `ReferenceFloat.fai`.
   The sample's `main` must use the registered large input. Keep it fast enough
   for the sample test to run under the JIT.
2. Add the [OCaml baseline](../benchmarks/fixtures/ocaml/baseline.ml),
   source dependencies, and a reviewed independent Rust comparison.
   Pin the new peer sources and all their inputs in `benchmarks/peers/`.
   Record the intended computation, boundary inputs, algorithm and
   construction costs in [the registry](../benchmarks/workloads.json).
3. Define the memory size curve and input unit in the same registry.
   Check scaling of the actual live data independently from execution time.
4. Add [named tests](../benchmarks/tests/) and update the workload
   counts in [Workloads](../benchmarks/src/Workloads.fai). Run all suites
   with explicit OCaml selection to check that the peers agree.

## Earlier measurements

Read historical snapshots with their retained exporter and matching source
revision. The [archive](https://github.com/Krzysztof-Cieslak/fai-old) preserves the
[earlier benchmark guide](https://github.com/Krzysztof-Cieslak/fai-old/blob/0251d3f4a7010ca4dd35611c7898a506656c0069/docs/BENCHMARK.md)
and compiler-specific harnesses. The original reports continue to describe
their recorded releases and workloads. In particular, a complete `fai run`
command includes startup and compilation, which were outside the old
in-process JIT timer.
