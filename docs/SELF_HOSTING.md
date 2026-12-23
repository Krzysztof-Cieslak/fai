# Bootstrapping Fai: a self-hosting feasibility study

**Status:** Historical feasibility study for [issue #41](https://github.com/Krzysztof-Cieslak/fai/issues/41).
The study used the Rust compiler. For the self-hosted implementation in
0.3.0-alpha, see the [current design decisions](MEMORY.md).

See [Bootstrapping the Fai compiler](BOOTSTRAPPING.md) for the implementation
sequence and qualification criteria. Incremental evaluation and optimization
start with the first supported language features.

**Recommendation:** Write the compiler in Fai, including the optimizer,
Perceus ownership analysis and the code that constructs low-level instructions.
Keep a Rust adapter to Cranelift and the existing native runtime for the first
self-build. Decide how much of the runtime to move once the compiler can
reliably rebuild itself.

The distinction matters for a single operation like releasing a list. A Fai
compiler can decide where the last use occurs and emit instructions to release
the list. Executing that release requires access to object headers, atomic
counts and the allocator. Those two jobs can move independently.

## What would count as success?

| Goal | Evidence | Rust still involved |
| --- | --- | --- |
| Self-hosted compiler | A compiler built from `.fai` sources rebuilds those sources and their standard-library dependencies on one host. Successive builds agree. | Cranelift adapter, native runtime and any explicitly recorded build tools |
| Production toolchain in Fai | The self-built compiler supports the language, packages, CLI, daemon, editor and test workflows with comparable performance across supported hosts. | Adapter and native platform services, including runtime primitives |
| Only the Cranelift adapter in Rust | An inventory of the build and shipped artifacts accounts for every remaining Rust component. Runtime operations have generated implementations or another platform provider. | Adapter, Cranelift and its dependencies |

The first goal needs neither cross-compilation nor another machine-code backend.
The third also requires decisions about third-party libraries: replacing our
own Rust sources would still leave dependencies such as `rustls` and `mio`.

## Size of the port

Source snapshot: [`f8d1c092`](https://github.com/Krzysztof-Cieslak/fai/tree/f8d1c0927e5c4b514ec1bba3abba2e81c4368b4d).
Counts cover tracked Rust files under each crate's `src/`, including comments,
blank lines and tests there. They exclude `fai-tests`, `fai-corpus`,
`fai-bench-workloads`, build scripts, separate test directories and external
dependencies. They measure the existing implementation; a port would also
have to replace services provided by dependencies such as Salsa.

| Area | Crates (without the `fai-` prefix) | Lines |
| --- | --- | ---: |
| Syntax and name resolution | `syntax`, `resolve` | 12,418 |
| Type system and exhaustiveness | `types` | 13,286 |
| Typed intermediate representation (Core) and optimizations | `core` | 18,557 |
| Ownership, borrowing and reuse | `rc` | 20,589 |
| Fai's code generator and Cranelift integration | `codegen` | 20,636 |
| Compiler services and tooling | `cli`, `contracts`, `db`, `diagnostics`, `driver`, `fmt`, `ide`, `lsp`, `package`, `package-store`, `server`, `span` | 34,092 |
| Installation and compiler selection | `installer`, `toolchain` | 2,448 |
| Native runtime and capability hosts | `runtime` | 33,149 |
| **Total** | | **155,175** |

The first five rows account for **85,486 lines** from syntax through code
generation. The remaining work includes the development tools and the runtime
that every compiled program relies on.

The same snapshot contains **564 tracked `.fai` files** under `std/`, `samples/`
and `packages/`. They provide a starting corpus for comparing parsers. Type
checking and execution must respect each project's module and package scopes.
There is already Fai code to study for [indexed syntax nodes](../packages/yaml/src/YamlParser.fai),
[explicit parser stacks](../packages/toml/src/TomlParser.fai) and
[union-find](../samples/algorithms/UnionFind.fai).

## Where to split the compiler

```text
Fai    source → names and types → Core → optimization → ownership
       → low-level instructions, symbols and data
                              │
Rust                   Cranelift adapter
                       ┌──────┴──────┐
                  object files    JIT image
                       │             │
                platform linker   execution worker
                       └──────┬──────┘
                       native runtime
```

### Two useful intermediate boundaries

**Before reference counting.** A front-end-only port could emit typed Core to
the existing Rust optimizer. This would require a new interchange format.
[`rc_lowered`](../crates/fai-rc/src/lib.rs) consults the compiler database for
callee borrowing, purity, record offset parameters and
[native calling conventions](../crates/fai-core/src/abi.rs).
The receiving side would need the corresponding declarations and facts, or a
way to recompute them without rechecking the original source.

**After reference counting.** The [run worker bundle](../crates/fai-core/src/wire.rs)
already carries lowered functions, ownership operations, calling conventions,
reuse entries and bounds information. It discards nominal type identities and
record labels. The [driver](../crates/fai-driver/src/backend.rs) can rebuild
this representation and run it through the just-in-time (JIT) compiler without
the query database. For a port that includes Perceus, this is a useful place
to compare implementations.

For an early ahead-of-time (AOT) build using that bundle, a new consumer would
have to emit [ordinary objects, reuse entries and the entry trampoline](../crates/fai-codegen/src/aot.rs),
then pass the runtime archive and native link inputs to the linker. The
bundle's shared-library paths serve the JIT; AOT also needs objects, library
directories and platform flags. Keep this experiment internal to a pinned
compiler version. It can retire when Fai generates low-level instructions.

### The proposed Cranelift adapter

Fai would decide how to represent a closure, when to unbox an `Int`, which
fields a caller owns and how to pass a result. Ownership analysis and emission
must agree on that application binary interface (ABI). Fai would express those
choices as typed blocks, values, loads, stores, branches and calls. Cranelift
would select machine instructions, allocate registers and encode machine code.

At the snapshot above, the [emitter](../crates/fai-codegen/src/emit.rs) calls
54 distinct methods directly through `.ins()`. That gives a starting
instruction vocabulary. The adapter also needs the following contract:

- **Request:** a format version, target and code-generation settings; function
  signatures and calling conventions; blocks with typed parameters, operations
  and terminators; stack slots, symbols, linkage, data, alignment and relocations.
- **Response:** object bytes with symbol identities for AOT. For JIT execution,
  the worker keeps the image and loaded libraries alive and returns execution
  results. Report errors against the originating function and operation so
  Fai can recover the source location.
- **Validation:** reject incompatible versions, invalid references, inconsistent
  signatures and malformed control flow before emission. Run Cranelift's
  verifier. Low-level code can still perform invalid memory accesses, so keep
  the interface private to trusted compiler processes.

Start with a file per batch of functions and a separate adapter executable.
The existing [process package](../packages/process/) can drive it. Measure
encoding, transfer and compilation separately before investing in a resident
worker or binary foreign-function interface. The current [public native interface](../llms.txt)
marshals scalars and strings and has no general `Bytes` or opaque-handle ABI.
Batching also avoids a foreign call for every instruction.

## The first self-build

Start on one host, for example x86-64 Linux, with an AOT compiler that accepts
an explicit list of sources and a fixed dependency graph. Use explicit helper
signatures, closed records and pure transformations where practical. Record
the features actually used by the compiler **and its transitive dependencies**.
Even a small compiler using `Array.map` must understand the callback's effect
parameter. Reject unsupported input with a located diagnostic.

Today the [Rust build script](../crates/fai-driver/build.rs) builds a static
runtime archive that the driver embeds in the compiler. An ordinary Fai
executable contains the runtime code it uses. To link another executable it
also needs access to the archive. Package the adapter, runtime archive,
required import libraries and link flags together for the chosen host. Check
their ABI version before each build.

1. **Pin the seed.** Build the existing Rust compiler from a recorded revision,
   Rust toolchain and lockfile. Record its `fai build-info`, the adapter and
   runtime identities, host target, linker and flags. This is stage 0.
2. **Build stage 1.** Use stage 0 to compile the Fai-written compiler. A frozen
   library with exported types and ABI metadata could help early experiments.
   For the self-build, supply the actual [standard-library sources](../std/).
   Preserve [trusted source origins](../crates/fai-types/src/std_lib.rs):
   only the standard-library loader grants access to `Prim.*` and the raw host ABI.
3. **Build stage 2.** Use stage 1 to compile the same compiler and library
   sources. Remove stage 0 from the execution path. Give the native adapter
   only the low-level program. Record executed tools and linked inputs so an
   accidental call to the old compiler is visible.
4. **Build stage 3.** Repeat with stage 2, identical inputs and a fresh output
   directory. Disable shared caches and the daemon for both rebuilds.

Compare **stage 2 with stage 3**. Both were produced by the same compiler
source through different generations of executables. Start with canonical
per-definition intermediate representation (IR), including ownership, layouts
and calling conventions, then compare objects and linked artifacts. Record
differences due to paths, timestamps or linker identifiers before normalizing
them. An unexplained difference blocks promotion. As a control, change a
diagnostic in the Fai source and verify that the rebuilt compiler emits it.

A reproducible compiler can reproduce a bug. Run the independent test corpus
against both builds and the Rust reference. Once releases can serve as seeds,
keep the compiler sources buildable by a pinned previous release. Wait until
the seed supports a language feature before using it in the compiler's source.
Retain the Rust seed and the intervening source revisions for recovery.

## Preserving the behavior that matters

### Types, ownership and generated code

Compare resolved names, inferred type schemes, effect rows and match coverage
on both valid and invalid programs. Normalize fresh variable names while
preserving which variables are shared. Check that an opaque alias remains
abstract to a client even when the backend uses its underlying layout.

Use integer IDs into arrays for syntax and type nodes. Keep the [inference
state](../crates/fai-types/src/infer/ctx.rs) local to a definition or mutually
recursive group. Thread one owner of the variable, record-row and effect-row
tables through unification. Array updates can reuse unique buffers; retaining
old solver snapshots could turn path compression into repeated full copies.
Measure copies and work on long variable chains and nested `let` bindings.

Start ownership insertion with explicit evaluation order, owned arguments,
balanced `Dup`/`Drop` operations and stack-safe loops for unbounded scans.
Honor native primitive ownership contracts from the start. Add borrowing,
reset/reuse, escape analysis, fusion and specialized calls incrementally.
Use the [Rust ownership verifier](../crates/fai-rc/src/verify.rs) on the
corresponding Core and keep runtime leak checks enabled.

One [existing reuse test](../crates/fai-codegen/src/reuse_tests.rs) makes a
useful acceptance case. `inc` adds one to every element of a list `xs` holding
the integers 1 through 50:

| Use | Required result | Expected allocation behavior with reuse enabled |
| --- | ---: | --- |
| `sum (inc xs)` | 1,325 | Recycle the unique list spine. |
| `sum (inc xs) + sum xs` | 2,600 | Preserve `xs`; allocate 50 more cells than the first case. |

Correct output alone would miss a regression that copied both lists. Also test
full-width integers, raw Float slots, generic calls, captured closures, opaque
types, specialized returns and shared values crossing tasks. Run the
[space](../crates/fai-tests/tests/perceus_space.rs) and
[storage](../crates/fai-tests/tests/perceus_storage.rs) checks alongside
execution tests.

### Incremental compilation and tooling

Batch execution suffices for a self-build. Preserve the existing query
boundaries from the first prototype: position-independent item summaries,
exported signatures, inference per recursive group and native objects per
definition. Retaining [Salsa](../crates/fai-db/src/lib.rs) behind a bridge
would keep a second Rust dependency in the compiler. To remove it, implement
dependency tracking, memoization and revision management in Fai.

Test each edit against a clean build. A comment should leave other modules'
inference untouched. Adding unrelated modules should leave the number of
inference queries rerun after a private body edit unchanged. A changed public
signature or borrowing summary must invalidate affected consumers. Exercise
recursive query convergence, cache eviction, concurrent snapshots and
cancellation on edit. Reuse the [deterministic work checks](../crates/fai-tests/tests/perf_guards.rs)
and measure cold builds, warm diagnostics, edit-to-test latency, peak memory
and generated-program speed separately using the [benchmark methodology](BENCHMARK.md).

Keep one semantic implementation behind the CLI, daemon and editor. Production
parity includes [package identities and locks](PACKAGES.md), diagnostic codes
and byte spans, editor overlays, [worker isolation and protocol compatibility](CLI.md).
The host surface needs binary standard I/O, process exit status control and
[Unix sockets or Windows named pipes](../crates/fai-server/src/transport.rs).
Include compiler sources and adapter versions in [build identities](../scripts/compiler-inputs.json)
before sharing caches. Native compiler CI covers Linux and Windows on
x86-64 and ARM64, plus macOS on ARM64. Manual releases qualify the full
[release target list](../scripts/release-targets.json).

## How far could the runtime move?

The [runtime](../crates/fai-runtime/src/lib.rs) supplies the allocator, object
layouts, closure application and resource finalization as well as host services.
The [JIT](../crates/fai-codegen/src/jit.rs) registers 302 distinct function
names through `sym!` at the surveyed revision, plus data symbols. Ordinary Fai
code cannot directly update a reference count in a raw heap header or switch
coroutine stacks. Three approaches could cover those operations:

| Approach | Benefit | Cost or constraint |
| --- | --- | --- |
| Retain the Rust runtime | Isolates compiler correctness from changes to memory management and scheduling. | Rebuilding the native archive from source still requires Rust. |
| Generate selected runtime functions from Fai | The same instruction representation can describe freestanding helpers such as `fai_dup`. Ordinary Fai code needs no pointer syntax. | The generator must preserve tag checks, atomic ordering, overflow guards and object layouts. Generated code still needs memory-safety review. |
| Add a privileged systems subset | Runtime authors could write low-level operations directly. | Requires raw memory and atomic operations, native calls and a compilation mode that can implement allocation and release without recursively invoking them. |

Try a generated helper behind the existing ABI before expanding the language.
Compare immediate, local, immortal and shared values against the Rust version.
Keep a common layout specification for generated helpers and inline code.
Replacing the [scheduler](../crates/fai-runtime/src/scheduler.rs), platform
stack switching, [I/O reactor](../crates/fai-runtime/src/reactor.rs) and
[native library bindings](../crates/fai-runtime/Cargo.toml) requires a separate
portability and resource-lifetime review. Retain established implementations
of security-sensitive libraries behind audited bindings.

## Effort and first experiments

These are rough **cumulative person-months** for experienced compiler engineers
with a stable language target and the existing tests available. The ranges
express planning judgment. No prototype has established a delivery rate.

| Outcome | Cumulative effort |
| --- | ---: |
| Parser and formatter with differential tests | 1–2 |
| Experimental single-host AOT self-build | 4–8 |
| Compiler with optimization and ownership parity | 12–20 |
| Production toolchain including incremental compilation | 18–30 |
| Extensive runtime replacement and platform qualification | 30–48+ |

The last range has the most uncertainty. Removing every Rust dependency outside
Cranelift also depends on finding qualified substitutes for the native libraries.
Estimate those substitutions individually after inventorying the target hosts.

Start with two independent experiments:

1. **Parse Fai in Fai.** Compare a Fai lexer, layout pass and parser with the
   Rust implementation on the corpus, malformed inputs and the parser's own
   source. Compare tokens, comments, syntax trees, diagnostic codes and UTF-8
   byte spans. Check formatter output for agreement and idempotence.
2. **Generate native code from Fai.** Feed a small program from the existing
   ownership pipeline to a Fai emitter and the proposed Cranelift adapter.
   Exercise the two `inc` cases above, recording compilation time, transfer
   cost and allocations. Compile the same functions through the existing
   emitter for comparison.

Use the results to decide whether to proceed with the solver and the first
self-build. If either experiment reveals excessive copying, stack growth or
transfer overhead, address that measured constraint while the components are
still small. The shipping compiler remains available throughout the experiment.
