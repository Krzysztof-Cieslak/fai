# Bootstrapping the Fai compiler

**Goal:** a Fai-written incremental, optimizing compiler efficiently and
reproducibly compiles itself. We also want evidence of what incrementality,
ownership analysis and optimization contribute when the application is the
compiler itself.

This is the implementation roadmap following the [feasibility study](SELF_HOSTING.md).
The study's batch self-build establishes a useful experiment. Qualification here
also requires warm edits, optimization evidence and bounded space. Keep the Rust
compiler available as the production tool and an independent reference throughout
development. The [shipping design](MEMORY.md) applies until a replacement is
explicitly qualified.

## How to develop the compiler

Use [one installed Fai compiler](../bootstrap/README.md#running-one-compiler-test)
for ordinary changes. Run the affected named tests and properties in
`compiler/tests`. They compile the edited implementation as part of the test.
For an optimization, check the transformation and its safety conditions, then
disable it on the same source, exercise a warm edit and compare with a fresh
database. A generation comparison cannot tell us whether these answers are right.

For [native ownership and space checks](../compiler/perceus/README.md), build
the workload with the compiler being evaluated. Check its answer, fresh
allocations, high-water marks and final release. Observe resource lifetime
through a separate effect, including on shared and unused paths. A change to
the emitter requires rebuilding the private compiler for these execution tests.

The [development commands](../bootstrap/README.md#trying-the-edited-compiler)
keep a known-good compiler available while editing its successor. They use
the installed SDK for the current host. An edit to a compiler test needs
only the test command. An edit to instruction selection can first be checked
with an in-memory instruction test, then exercised by compiling a sample
with the edited compiler. A broken edit leaves the installed compiler usable.

Limit the **language surface** of early versions. For each supported feature,
implement its semantics, efficient representation, relevant optimizations and
invalidation rules together. A cold build evaluates the same queries against an
empty database. A control that disables an optimization is a test input.

Each numbered section below corresponds to one pull request in a single native
GitHub stack, in dependency order. Group changes into independently reviewable
commits within each branch. Document the evidence and remaining limitations as
the work lands. Keep experimental tools separate from the public `fai` commands,
published packages and release channel.

**Merge policy:** keep [stack #995](https://github.com/Krzysztof-Cieslak/fai/stack/995)
open throughout development. The first four PRs already form the base at
`3a5e16df`. Leave that base in place. Keep the remaining branches separate
from `main`, including after their individual CI runs pass. Do not merge any
further part of this stack or enable auto-merge. Review the complete compiler
and qualification evidence together before requesting explicit approval to land.

### Architecture

- `compiler/` is a private Fai package. Use the standard library initially.
  Use explicit capabilities for files, environment, console and child processes;
  `ProcessHost.native` can run a file-based adapter without an extra package.
  Keep I/O at the edges. Use typed IDs, indexed arenas and explicit worklists for
  unbounded traversals. Measure copies when threading solver and database state.
- A long-lived workspace owns source inputs, membership, origins, target,
  configuration and a revisioned query database. Keep spans available for
  diagnostics; position-independent item and signature summaries let semantic
  work survive source movement. Inference runs per definition or recursive
  group. Stable exported signatures isolate callers from private edits.
- Fai owns types, typed Core, optimization, ownership, calling conventions,
  layouts, instruction construction, symbols and reachability. Small summaries
  for inlining, purity, borrowing, reuse, escape, bounds and ABI let callers
  depend on exactly the facts they use. Track generated loops, wrappers and
  specialized entries too. Cache native objects per definition.
- A private Rust adapter takes versioned batches of **low-level** operations.
  Include target/settings, signatures, typed blocks and values, stack slots,
  terminators, imports, data, alignment and relocations. Check references,
  control flow and signatures, run the Cranelift verifier and return objects
  or errors indexed by function and operation. Keep the source map in Fai.
  Validation does not make arbitrary machine programs safe to execute.
- Keep the existing native runtime and host linker. Start on
  `x86_64-unknown-linux-gnu`. Account for the runtime archive, its native
  libraries and ordered flags, ABI, instrumentation and adapter identities.
  The adapter must work without any Rust compiler phase or query database.
  Runtime replacement and cross-compilation are independent investigations.

```text
sources → parse → item summaries → interfaces → resolve → infer group
        → typed Core → optimized Core → ownership → native IR → object
                            ↑                ↑          ↑
                 eligibility and purity     │      representation
                                   borrow/reuse/escape/bounds
```

This diagram shows logical dependencies. A request demands the needed results
from the database. Compilation of independent misses can be batched in parallel;
collection and linking order must remain deterministic.

## 0. Reference implementation and measurements

See [Compiler development tools](../bootstrap/README.md) for the seed,
private package checks, SDK and reference commands.

1. Pin an exact Rust seed revision, compiler inputs, Rust toolchain, lockfile,
   target and profile. Rebuild or verify the seed using the existing
   [bundle tooling](../scripts/compiler.py) and `fai build-info`. Retain
   checksums, link settings and reproducible invocations.
2. Establish a private compiler executable, shared source conventions and tests.
   A failed request must be distinguishable from a successful `Unit`-returning
   invocation. Check both process termination and structured results.
3. Create a reference harness and deterministic corpus discovery. Include
   `std/`, `samples/`, `packages/`, compiler sources and compiler fixtures.
   Parse individual files; check and execute programs in their real source
   scopes. Treat negative fixtures as expected diagnostics. Preserve seeds,
   inputs and useful differences. Add observations for each phase as it lands.
4. Extract a relocatable SDK with the runtime archive, native dependencies,
   standard-library **sources** and compatibility metadata. The trusted loader
   alone grants access to `Prim.*` and raw host declarations. A disk path that
   looks like `<std>/…` grants no privileges. Reject incompatible kits.
5. Inventory language features, intrinsics, optimization mechanisms and their
   tests. Distinguish parsing, typechecking and reachable native requirements.
   Record reference query work, allocation/space and timing baselines. Keep
   generated tools, caches and machine-specific reports under `target/bootstrap/`.

**Exit:** reproduce the seed, run the private package, link outside Cargo's
build directories, replay references and demonstrate that the harness detects
a deliberate mismatch. Record the inputs and scope of each measurement.

## 1. Three architectural experiments

### Incremental computation in Fai

Build the query engine alongside the first consumers. Use Salsa's observable
behavior as a reference. Review the replacement against the risks documented in
[MEMORY.md](MEMORY.md#L629) before relying on it.

1. Stable input, query and revision identities; typed memo tables.
2. Automatic dependency recording, including removal of obsolete edges on
   re-evaluation. Separate the last verification revision from the last change
   to a result. Stop propagation when re-evaluation yields an equivalent result.
3. Revision-correct diagnostics and event traces. Replay additions, removal,
   replacement, failing inputs, repairs and reverts against a fresh database.
4. Recursive query convergence with analysis-specific initial values, monotone
   updates, finite bounds and conservative recovery. Type inference groups and
   call-graph cycles differ: borrowing can cross explicit signatures and files.
5. Bounded eviction, immutable snapshots, concurrent reads, cancellation on
   edits and retry without publishing a stale revision. Measure dependency
   visits, table copies, snapshot retention and memory over thousands of edits.

   The reverse index leaves room before each reader for new dependencies
   discovered during an edit. A first read of a constructor can depend on
   the already checked catalogue and register before its reader. Every edge
   still points to a strictly earlier priority. If the new query needs a
   later result, a second missing dependency or the reader itself, transfer
   both suspended computations to the ordinary demand stack. A full cache
   keeps the ordinary eviction path.

6. Persistent artifact identity and safe publication. Include emit-ready IR,
   consumed callee facts, target, compiler/adapter/runtime identities, settings
   and instrumentation. Test cold-process hits, stale entries and eviction.

### Incremental syntax and formatting

Implement UTF-8 byte sources, half-open spans, scalar columns, symbols, trivia,
diagnostics and arenas. Follow with lexer, offside layout, Pratt expressions,
declarations, patterns, type and effect grammar, interfaces, imports, foreign
declarations and contracts. Preserve literal spellings, integer range checks,
Unicode escapes, nesting limits and recovery at the next declaration.

Expose parsing and span-free item summaries as queries from their first use.
Compare tokens, layout, comments, trees and diagnostics across the corpus,
malformed generated inputs and the compiler's own source. Check exact formatter
output and idempotence on clean inputs; preserve erroneous text. Verify comment
edits move diagnostics while unchanged summaries cut off downstream work.

### Optimizing native backend

Implement the instruction protocol, Cranelift adapter and Fai emitter. Start
with arithmetic, branches, calls, loops and data. Use Rust-produced typed Core
fixtures to test Fai optimization and ownership. The existing
[worker format](../crates/fai-core/src/wire.rs) is a useful post-ownership
emitter input; it erases nominal identities and field labels. Keep both fixture
paths outside the self-build.

Exercise raw integer register calls, stack-safe recursion, A-normal evaluation
order, duplication, last-use drops, borrowed captures and projections, per-argument
primitive ownership, reset/reuse and object caching. Check corresponding Core
with [the ownership verifier](../crates/fai-rc/src/verify.rs). For the
[50-element list test](../crates/fai-codegen/src/reuse_tests.rs#L76), require
1,325 for the unique case and 2,600 for the shared case, with exactly 50 more
allocations when shared. Disable reuse as a control. Measure encoding, transfer,
compilation and linking separately.

**Exit:** demonstrate all three experiments. Address excessive copying,
unbounded stack or retained memory, invalidation errors and costly transport
before expanding the language. Reassess effort from measurements.

## 2. First end-to-end incremental optimizing compiler

Compile modules, integer and Boolean values, functions, local bindings,
conditionals and recursion. Implement stable module and definition identities,
signature pairing, scope/visibility checks, dependency groups, basic inference,
typed Core, optimization, ownership, native emission, entry validation and
linking. Reject unsupported inputs with located diagnostics.

**Exit:** direct register calls, raw integer arithmetic, constant-stack tail
loops and allocation-free scalar loops work from source. Unchanged warm checks
run no inference. Private edits have workspace-size-independent work. In the
two-function [borrowing fixture](../crates/fai-tests/tests/perf_guards.rs#L620),
`x + 1` → `x + 2` recompiles one object; `x + 1` → `0` changes the borrowing
summary and recompiles two. Verify with five and fifty unrelated modules.

## 3. Functional core and ownership

Add Hindley–Milner polymorphism, recursive groups, higher-order functions,
closures, partial application, unions, aliases, pattern checking and lists.
Implement path compression, occurs checking and level-based generalization with
solver work counters. Compare inferred locals as well as exported schemes;
canonicalize fresh variables while retaining sharing. Preserve strict initializer
and argument order, including traps.

Implement direct saturation, bounded helper inlining, escape analysis, static
and stack closures, constructor elimination, compact data, tail recursion
modulo constructors, interprocedural borrowing and reuse-token forwarding.
Verify ownership in Fai and cross-check against Rust during development.

**Exit:** type and diagnostic fixtures agree. Re-run edits that preserve and
change each summary. Demonstrate list reuse, stack safety, independent ownership
of shared snapshots, bounded live and backing storage, and full release.

## 4. Efficient data processing

Add tuples, records, arrays, strings, bytes, Floats and collection combinators.
Develop canonical field layouts, scalar replacement, specialized argument and
return conventions, unique updates, buffer growth, borrowed reads, array
representations, bounds proofs, fusion and callback specialization together.
Keep full-width integers, IEEE bit patterns and generic boundaries correct.
Prevent transformations from changing effects, traps or termination.

**Exit:** verify generated loops and their dependencies against clean builds.
Exercise shadow bounds checks, source-identical allocation controls and the
relevant [algorithm workloads](BENCHMARK.md). Review throughput and memory
separately.

## 5. Language coverage and compiler services

Complete row polymorphism and offset evidence, effect rows and subsumption,
capability instances, dictionary elimination, opacity, foreign calls and
specialized options/results. Keep source opacity separate from physical layout.
Cover every construct required by the compiler and transitive library sources.

Implement contract checking, generation, shrinking, supervised execution,
JIT support, parallel compilation and long-lived sessions. Share semantic
queries across requests. Exercise real edit-to-diagnostic and edit-to-test
workloads including errors, cancellation and recovery.

**Exit:** the compiler checks its own sources, can emit its complete reachable
program, passes independent semantic and native tests, and demonstrates the
required optimization and incremental behavior for each supported construct.

## 6. Self-build and architectural qualification

| Generation | Producer | Inputs |
|---|---|---|
| 0 | Pinned Rust toolchain | Rust seed sources and locked dependencies |
| 1 | Rust seed | Fai compiler and its standard-library sources |
| 2 | Generation 1 | Same Fai sources, SDK and build settings |
| 3 | Generation 2 | Same Fai sources, SDK and build settings |

**Why compare 2 and 3?** Generation 1 is the Fai compiler compiled by
the Rust compiler. Generation 2 is the first copy compiled by Fai. Can
that copy compile its own source and produce exactly itself? Generation 3
is the answer. A mismatch can reveal a miscompilation of the compiler or
a nondeterministic build. For example, a mistake compiling an optimizer
in generation 2 can cause it to emit different code for generation 3.

A match establishes reproducibility for these inputs. A compiler that always
forgets to reuse a list cell can still reproduce itself perfectly. A Fai
test that counts the cells in a 50-element map catches that mistake.
Run the isolated rebuild when qualifying a candidate or diagnosing a
self-build discrepancy. It is outside the ordinary edit and test cycle.

Use fresh directories and isolated caches for the two rebuilds. Record every
executed tool and linked input. Exclude the seed, Cargo outputs, Rust reference
tools and precompiled Fai modules. Reject missing inputs. Change a diagnostic
and a reachable helper in controls, then verify the expected changed behavior.
An intentional type error must stop the build.

Compare generations **2 and 3**: inputs, reachable definitions, canonical typed
and ownership IR, layouts, ABI, low-level instructions, object bytes and linked
executables. Preserve raw artifacts and document any normalization of paths,
timestamps or linker identifiers. Unexplained differences block qualification.
Run independent tests against the seed and each candidate.

Separately replay warm edits to the compiler itself. Measure generation 2:
generation 1's executable was optimized by Rust. Rebuild the same compiler
sources with one mechanism disabled at a time (reuse, borrowing, fusion,
scalar replacement, inlining), then run the same workload and compare with
the enabled build. Compare incremental work against fresh evaluation. Require
equal answers and record costs as well as savings, including the cost of the
analyses. Retain the seed and source history for recovery. Once a release can
serve as seed, keep the compiler buildable with a pinned previous release.

## 7. Production migration

Qualify package graphs, locks, native inputs, CLI and JSON compatibility,
daemon transport, editor overlays, LSP, test reporting, distribution and
recovery. Run [native CI](../.github/workflows/bootstrap-native.yml) on Linux
and Windows (x86-64 and ARM64) and macOS (ARM64). Manual compiler releases
retain the full [release target list](../scripts/release-targets.json).
Keep a single semantic implementation across clients. Switch the production
channel only after compatibility, performance and reproducibility review.

### Replacement review

Record one candidate commit, its seed and SDK, the isolated rebuild and the
native reports. A change to the compiler, tests or comparison tools requires
fresh evidence for the new revision. Before changing the default compiler:

1. Rebuild from the pinned seed and [Fai 0.2.0](../bootstrap/RELEASE_COMPARISON.md).
   Verify every intermediate producer and compare the resulting object bytes,
   typed and owned IR, and executables on the same host.
2. Review the original assertions, Fai counterparts, remaining differences
   and explicit exclusions separately. Include the public diagnostics for
   invalid programs and the inferred types of valid programs. Decide which
   differences users can rely on, especially local generalization, recursive
   equations and first-class operator values. Document any migration.
3. Compare [implementation edits and public commands](../bootstrap/README.md#timing-implementation-edits)
   on the same machine. Report cold costs, unchanged reads, edits, repairs,
   test latency and build latency separately. Check memory at fixed input size
   over increasing edit counts.
4. Exercise the relocated installation from a clean home, including a warm
   daemon, a restart, a damaged installation and recovery. Verify that the
   previous compiler still works with its own daemon and cache. Run the
   release checks for every target intended for distribution.

Record owner approval before landing the open stack. Publishing a compiler
and changing the stable channel are separate release actions. Retain the
previous verified compiler, SDK and release manifest for rollback.

### Retiring the Rust compiler

The intended steady state is that the previous **Fai-built release** builds
the next one. Pin an exact, verified producer and SDK for each host. Keep
the compiler source buildable by that producer. When adopting new language
features in the compiler, first ship a producer that accepts them. Retain
the old binaries, source revisions and build instructions for recovery and
for bringing up a new host. An empty machine still needs a first compiler.

There are two separate dependencies to remove:

1. **Building the Fai compiler.** A trusted private kit already supplies
   the compiler, client, adapter, standard sources and runtime archive.
   With the native linker installed, editing and building `compiler/src`
   through that kit needs neither Cargo nor the Rust compiler sources.
   CI still builds the first Fai executable with the Rust compiler; change
   that input to a pinned Fai release after it has been qualified.
2. **Building the tools around it.** The [private client](../crates/fai-cli/examples/bootstrap_client.rs)
   still links the shared [driver](../crates/fai-driver/Cargo.toml).
   Its [session](../crates/fai-driver/src/session.rs) stores source and package
   state in `FaiDatabase` and loads the standard library through `fai-types`.
   Its [diagnostic conversion](../crates/fai-driver/src/candidate/operations.rs)
   uses the Rust phases' code tables. The [editor bridge](../crates/fai-driver/src/candidate/index.rs)
   and [LSP](../crates/fai-lsp/Cargo.toml) share `fai-ide` result types.
   Separate source storage, diagnostic definitions, protocol types and SDK
   packaging from the old compiler phases. Then build the client, daemon,
   editor, installer and release tools from a checkout that excludes those
   phases, and run the public command and recovery checks on every host.

Once both builds work independently and the replacement has been approved,
the Rust language implementation can leave the active tree. Preserve its
last release in Git and move any remaining critical assertions to Fai or
to the native component they exercise. The [runtime](../crates/fai-runtime/Cargo.toml)
and [Cranelift adapter](../crates/fai-clif-adapter/Cargo.toml) have independent
jobs and no dependency on the old language implementation. Rebuilding those
components from source still requires Rust.

## Independent qualification evidence

Keep this evidence alongside the routine Fai tests. Refresh it for the
candidate under review. During development, replay an independent
comparison when it answers a specific question about a behavior or a
discrepancy.

### Comparing compiler design tests

Run every Rust library test, including properties, in `fai-db`, `fai-syntax`,
`fai-fmt`, `fai-resolve`, `fai-types`, `fai-core`, `fai-rc`, `fai-codegen` and
`fai-contracts`. Record the original input and the facts each test checks.
When a Rust assertion can consume a Fai answer, run it again and retain the
ordered replies. For example, a local type comparison must preserve sharing
between variables, and an instruction check must see the actual instructions.
Record weaker checks such as matching arity separately.

Tests of private data structures need an independently executable equivalent.
Link each uncovered, partial or differing test to a named Fai case, using
generated properties for generated laws. Require those cases to pass on the
seed and all three generations. A passing counterpart or a successful run
with one optimization disabled leaves the original difference visible.
Review changes to the [coverage inventory](../bootstrap/test-coverage.tsv) and
[case links](../bootstrap/counterparts.tsv) together.

Run the [fault checks](../bootstrap/README.md#checking-what-the-counterpart-tests-detect)
with the same installed candidate. Each named test must detect its specified
implementation edit twice and pass again after repair. Verify the failed
assertion's source, the property counterexample when applicable, and zero
query executions and dependency visits on the repeated failure. A worker
crash, compiler error or timeout leaves the case unverified.

Report selected integration tests separately from the full library targets.
Keep the original Rust assertions run on Fai-built images and installed clients
in disjoint inventories. The [comparison guide](../bootstrap/README.md#comparing-compiler-tests)
describes which checks exercise the implementation directly and how to replay
the evidence.

Check [ownership coverage](../bootstrap/README.md#perceus-coverage) against
libtest discovery, including generated tests and child processes. Retain
original allocation and object-reader differences alongside their controls.
Check the [published Rust release](../bootstrap/RELEASE_COMPARISON.md) as a
separate producer and account for changes since the pinned seed. When a
reference answer contradicts a language rule, record the disagreement and
require an independent answer from the Fai implementation.

Compare the compiler's own types structurally across implementations.
Require identical exported schemes after renaming and preserve variable
sharing across every named local in each definition. Review the recorded
[specializations](../bootstrap/type-specializations.tsv) of private schemes
and local environments. Each substitution must reproduce the complete Rust
observation, including row tails. Keep this comparison separate from the
byte-for-byte check of successive self-builds.

### Acceptance criteria

| Property | Evidence |
|---|---|
| Semantics | Independent answers, reference comparisons, malformed-input recovery and precise byte spans |
| Incremental correctness | Every revision agrees with a clean evaluation, including errors and native artifacts |
| Invalidation precision | [Execution counts](../crates/fai-tests/tests/perf_guards.rs), positive invalidations and unchanged dependents |
| Optimization | Expected IR or code shape, semantic barriers and [single-control comparisons](../crates/fai-tests/tests/allocation_controls.rs) |
| Ownership | Path verification, leak checks, unique/shared controls and resource lifetimes |
| Space | [Live objects](../crates/fai-tests/tests/perceus_space.rs), [retained storage](../crates/fai-tests/tests/perceus_storage.rs), copies and process RSS reported separately |
| Complexity | Deterministic work counts as input and unrelated workspace size grow |
| Reproducibility | Stable outputs, recorded source/build identity, settings and replayable invocations |
| Performance | Cold compilation, warm diagnostics, edit-to-test, native execution and memory measured separately |

Use deterministic guards in CI. Collect wall-clock measurements on identified
machines with uninstrumented builds, following [BENCHMARK.md](BENCHMARK.md).
The feasibility study's batch estimates do not cover all these requirements.
