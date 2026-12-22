# Fai-written compiler

This is a private package for developing the compiler on the stable Fai
surface. Start with the [development commands](../bootstrap/README.md) and
[qualification criteria](../docs/BOOTSTRAPPING.md). The installed compiler
is still the Rust implementation.

## Query model

`Query.Database inputKey queryKey inputValue result` owns typed inputs, pure
evaluators and the memo table. An evaluator requests inputs and other queries
through `Input` and `Demand`. The continuation receives the answer and may
request a different dependency next time. The engine replaces the previous
edges when the evaluator completes, even if its result stays equivalent.
The equivalence predicate must preserve every fact that consumers can observe.
Keys and inputs must support structural comparison; computations and
continuations are never compared.

Each memo records when its value changed and when it was last verified. Reads
validate dependencies in their original order, stopping at the first changed
edge. A clean read on a verified revision skips dependency traversal. The two
list queue bounds resident entries in insertion order; a zero capacity retains
all results. Persistent ordered dictionaries share unchanged paths between
snapshots. An explicit work stack handles deep dependency chains. A trace
belongs to one request and records executions, hits, cutoffs and edge checks.

`QuerySession` runs readers on immutable snapshots, rechecks the current input
revision at publication and between chunks of 128 engine transitions, and
restarts obsolete reads. A single evaluator step, including a file parse, can
run to completion between checks. Completed readers of the same revision
merge their results. A cancelled task cannot lose the session's channel token.
`FixedPoint` models bounded monotone groups of recursive facts. Ordinary
cycles return the offending key. The experiments cover both descending borrow
facts and ascending reuse facts; the compiler's general call graph is still
under development.

`Query.indexed` adds a reverse index for repeated requests over a resident
workspace. Completion order supplies a topological order. A changed input
enqueues its immediate readers. A changed result enqueues its own readers;
equivalent results stop propagation. A priority queue coalesces changes and
stops at the requested key. If a new dependency breaks the established order,
the ordinary demand stack revalidates the remaining work. Eviction and
concurrent publication discard the affected index and retain ordinary memo
validation. Standalone `Query.create` retains the pull-only behavior.

## Front end

`SyntaxQueries` connects source bytes, positions, tokens, layout, parsing,
item summaries and formatting. A parser consumes both source text and token
ranges, so `1` → `2` reaches the tree even with identical token categories
and byte spans. Item summaries exclude body positions and text; formatting
retains trivia. File-relative spans are half-open UTF-8 byte ranges. Typed
node IDs index per-file arrays built from reversed lists. `Pretty` measures
groups in Unicode scalars and delays line suffixes until punctuation is final.

## Native object experiment

`KernelQueries` reads a test-only postorder projection of typed Rust Core for a
single `List Int -> List Int` function. `ListLoop` checks the exact list
decision, projections, pure arithmetic and recursive tail before producing
an ownership program. `ListVerify` checks each transfer, and `ListWire` lets
the reference interpreter check the same actions. `ListEmit` uses a
destination-passing loop and the SDK runtime for boxed integers, projections,
reset and reuse. `Machine` and `MachineJson` describe the
[private Cranelift protocol](../bootstrap/PROTOCOL.md).

The harness supplies a trusted adapter path and a digest of the compiler,
adapter and SDK. `ObjectStore` combines that identity with the full batch
and stores a verified object using an atomic temporary-file replacement.
`list-kernel` is for this bounded compiler experiment only; arbitrary Fai
sources cannot yet be compiled by this path.

## Scalar compiler

`fai-boot scalar check FILE...` checks a single local source group. Every file
declares one module. Definitions support explicit public/internal/private
signatures, private inference, local bindings, direct saturated calls,
recursion, `Int`, `Bool`, `Unit`, `if`, unary negation, `not`, arithmetic,
comparison and short-circuit operators. `Runtime` makes the default console
available for `writeLine` of a literal or `Int.toString` expression. Unsupported
syntax produces a located diagnostic. No user file receives intrinsic access.
The Rust compiler remains the reference for the full language.

`ScalarQueries` embeds `SyntaxQueries` in the same database. Positions live
in each file's site table; a definition uses root-relative node IDs. Explicit
signatures cut the type inference graph. `ScalarBackend` computes a separate
decomposition for calls across module and signature boundaries, with a small
query for each definition's outgoing edges. An observed scalar parameter
propagates back through direct forwarding calls. The direct ABI omits only
unobserved parameters; every actual still evaluates in order. `ScalarAbi`
checks this proof and the typed calls. `Flow` computes implicit arguments for
control-flow joins and keeps self-tail arguments in registers. General
recursion uses ordinary calls. The launcher only supports the default runtime
and `main : Runtime -> Unit` with an optional Console effect.

The native driver takes trusted absolute tool paths from the harness:

```text
fai-boot scalar build MODE ADAPTER IDENTITY CACHE WORK CC SDK [FLAGS...] -- ENTRY [FILE...]
fai-boot scalar session MODE ADAPTER IDENTITY CACHE WORK CC SDK [FLAGS...]
```

The first form selects the entry file, checks all files, then links just the
reachable definitions and the launcher. `WORK` must be fresh. `MODE` is
`default`, `no-fold`, `no-borrow` or `no-loops`. A session reads a command
and the complete set of paths on each line, separated by tabs. `check`
checks all files, `objects` demands every definition, and `build` selects
the first path as the executable entry. The private text protocol excludes
tabs and newlines in paths. The tool configuration and cache identity are
fixed during a session. Each response includes a version and explicit success
or failure; failures never return a stale executable.

The measured query work excludes enumerating files, reading their bytes,
rendering all results and invoking external tools. These operations still
cost time proportional to input or output size. The session retains only its
latest successful artifact selection in memory. Its external work directories
and persistent objects are owned by the harness.

## Functional compiler

Use `fai-boot functional check FILE...` or substitute `functional` for
`scalar` in the build and session commands above. The checks report the
inferred types of local binders as well as definition signatures. The
`functional audit MODE FILE...` command exposes ownership operations to
the Rust test oracle. Modes are `default`, `no-inline`, `no-constructors`,
`no-loops`, `no-borrow`, `no-tokens`, `no-stack` and `no-reuse`.

`FunctionalFile` gives expression and pattern slots stable identities within
each definition. `Algebra` resolves nominal constructor families and expands
transparent aliases. `Unify` solves shared type graphs with levels, path
compression and an iterative occurs check. Generalization names all the
types within a binding together. Readback checks expansion bounds before a
large inferred type reaches a renderer. `PatternMatrix` specializes the
current column, including alternatives, for coverage and usefulness.

`FunctionalLower` sequences field and argument evaluation, lifts lambdas,
separates saturated direct calls from partial and indirect applications,
eliminates directly matched constructors, and inlines small, same-file leaf
helpers. `Anf` records native integer and uniform representations. The
control-flow graph has explicit join arguments; backwards liveness determines
the other values needed on each edge. `Ownership` inserts acquire and release
operations, including distinct cleanup on each branch. Borrowing propagates
over recursive call components and respects changing loop arguments. `Reset`
pairs dead projected cells with later constructions and eligible calls.
`OwnershipVerify` checks ownership counts, loan lifetimes, calling conventions,
token consumers and outgoing transfers before native emission.

`NativeBatch` emits a direct register entry, a static closure and uniform
bridge for each named function. Lifted closures are static when capture-free,
stack-resident when used only as saturated callees in their frame, and
heap-allocated otherwise. A recursive list constructor can pass its tail
destination through the loop. Small mutually tail-recursive groups can share
control flow when all rewritten calls return directly and the bodies have
no frame-local addresses. Other calls retain normal native frames. The
launcher uses the runtime's entry shim, including leak checks and optional
RSS reporting.

The functional target currently understands explicit local source groups,
the core primitive types, `List`, `Option`, `Result`, user-declared unions
and transparent aliases, and a small set of primitive operations. It
supports pure and Console-using programs plus forwarded callback effects.
The full standard-library source graph, general capability rows, opaque
definitions and package imports still require additional language coverage.

## Data and generated loops

`fai-boot data check SDK FILE...` authenticates nine standard-library sources
against the digests in `Library` and adds them under reserved input identities.
`data audit MODE SDK FILE...` includes those modules and synthesized functions.
`data build` and `data session` take the same arguments as `functional build`
and `functional session`, including the SDK after the linker argument. User
paths cannot name the reserved inputs. A changed standard source requires a
review of the native rules as well as a digest update.

The solver unifies structural record rows with disjoint label constraints.
Closed field positions sort by label; initializers still evaluate in source
order. Integer-spelled expressions use their inferred numeric representation.
The parser rounds decimal Float spellings by exact midpoint comparison when
one hardware operation on exact operands is insufficient.

`Anf` represents a scalar Float as a binary64 register. Fixed tuples and
closed records of up to eight Floats travel as groups of registers through
branches, recursive edges and direct calls. The low-level signature selects
the private Cranelift convention above two results. At a uniform boundary the
group becomes a data cell with raw scalar slots; a generic constructor can
also supply boxed fields. The reader checks that layout before loading
components. Mixed products use the runtime's scalar bitmap.

`NativeRule` specializes saturated numeric and buffer readers. `IndexProof`
tracks signed lower bounds and strict upper bounds for one buffer at a time,
intersecting evidence at joins. Native array writes require a sole local
owner and enough capacity. Shared updates and growth use the runtime. A
same-type map over a materialized numeric array can keep a unique buffer;
fixed Float record elements additionally require the complete expected
header and a sole owner before writing a field.

`Pipeline` recognizes direct standard producers, maps, filters and left
folds, sums and lengths. Literal callbacks and known saturated named
functions can run directly. Crossing a stage requires a bounded proof of
totality, purity and scalar element types. A retained source is traversed
in place; unknown callbacks, nested lifted lambdas and unsupported pipelines
keep their library calls. `CollectionLower` emits each loop under its
owner and source site, with independent call, ownership and object queries.
The loop parameters include its captured inputs. A changed helper body can
therefore regenerate a loop without replacing the caller's machine code.

Additional controls are `no-native`, `no-spread`, `no-bounds`,
`shadow-bounds`, `no-collections`, `no-callbacks`, `no-fusion` and
`no-map-reuse`. Run `python3 scripts/bootstrap.py data` from the repository
root for the native comparisons. The target still uses a restricted Prelude
and Console entry. It checks user examples for a Boolean result; running
contracts and compiling the full compiler require additional work.
