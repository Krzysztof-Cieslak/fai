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
