# Fai — Language by Example

The `.fai` files in this directory demonstrate the language's syntax and standard
library. Compiler tests check parsing, canonical formatting, and type checking;
execution and contract suites cover runnable examples and properties. Multi-file
applications and package examples have their own integration tests.

From the repository root, start with:

```sh
fai run samples/Hello.fai
fai check samples/Capabilities.fai
fai test samples/Properties.fai
```

Each file declares a module. Many are standalone; examples that refer to another
file need their project context. Operations use qualified names such as
`Float.sqrt` and `Int.toString`. Core types and capability interfaces, including
`Console` and `Runtime`, are available through the auto-imported `Prelude`.

## Conventions

- Indentation is significant (offside rule); canonical layout is 2 spaces, no
  tabs (pinned by `fai fmt`).
- `public` exports a binding; `internal` restricts it to the same package origin.
  Bindings without either modifier are private to their file.
- Every exported binding has an explicit signature on its own line above it.
- Type variables are F#-style: `'a`, `'k`, `'v`.
- Equality is `=`, inequality is `<>` (both structural).

## Canonical formatting (what `fai fmt` enforces)

- 2-space indentation, no tabs; one statement/branch per line.
- `match` arms align with the `match` keyword; each arm starts with `| `.
- Multi-line record/list elements use a leading-comma layout.
- A binding groups with the `example`/`forall` declarations directly beneath it
  (no blank line within the group); exactly one blank line separates groups; the
  file ends with a newline.
- `fmt` is idempotent: formatting already-formatted code is a no-op.

The canonical layout keeps generated and handwritten code consistent for review.

## Named test suites

[`NamedTests.fai`](NamedTests.fai) demonstrates pure named checks, an effectful
temporary-file scenario, and explicit skipping. Run it with `fai test
samples/NamedTests.fai`; use `--list` for discovery without running callbacks.

## Recursive traversals

[`ChunkScores.fai`](ChunkScores.fai) scores a sequence in one piece or
combines independently prepared chunks. [`ReadingColumns.fai`](ReadingColumns.fai)
builds two lists together, while [`EventRouting.fai`](EventRouting.fai) adds
each item to just one result. Both show a direct recursive definition and
a constant-stack version for long inputs. Use `fai -C samples query memory
ReadingColumns.columns --explain` and compare `ReadingColumns.columnsWithAccumulators`.
The `forall` contracts check that the definitions agree on generated lists.

## Streams and explicit suspension

Start with [`Streams`](Streams.fai) for a range, filter, map and fold. Each
example below runs independently with `fai run samples/Name.fai`. Use
`fai test` on the same file to check its examples and properties.

| Example | What to observe |
|---|---|
| [StreamProducers](StreamProducers.fai) | Take a finite prefix of an infinite recurrence and pair it with a repeated label. |
| [StreamDemand](StreamDemand.fai) | Stop filtering at the first match, skip a failing tail, then pull the same effectful position twice. |
| [StreamPipelines](StreamPipelines.fai) | Flatten batches, skip zero adjustments and report successive balances. |
| [StreamSnapshots](StreamSnapshots.fai) | Read a preview and the complete remainder from the same pure tail. |
| [PagedReadings](PagedReadings.fai) | Build pages with `unfold` using an array cursor and a short final page. |
| [LazyTreeTraversal](LazyTreeTraversal.fai) | Defer the remaining subtrees until the reader requests another leaf. |
| [ResumableComputation](ResumableComputation.fai) | Expose the next action to callers as an ordinary function. |
| [BudgetedSearch](BudgetedSearch.fai) | Keep a pending search opaque and limit the number of predicate calls per advance. |

`Stream.uncons` returns the next element and tail together. Continue from
that tail for file or network input. Pulling the original position again
can repeat an effect.

## Validating input

[`ValidatedReadings.fai`](ValidatedReadings.fai) parses sensor data into
`Result (Reading Int) String`. A value outside the sensor's range is a valid
reading. The error case preserves the original malformed text.

[`StockUpdates.fai`](StockUpdates.fai) parses `name=count` lines into a
two-parameter `Change` union. `tea=0` keeps the item with zero stock;
`tea=` removes it. Applying the changes returns a dictionary or the first
malformed line.

## Package imports

The [`package_imports/`](package_imports/README.md) example demonstrates explicit
external imports, public module re-exports, and shared nominal type identity.
Its dedicated compiler integration test supplies the package environments and
checks formatting, types, and contracts.

## `algorithms/` — runtime benchmark samples

The `algorithms/` subdirectory includes arithmetic, sorting, collections, strings,
and other runtime workloads. Dedicated compiler tests check formatting, types,
contracts, and results against reference implementations.

Cross-language performance reports compare native AOT executables, while the JIT
suite provides Fai regression coverage. See the
[benchmark guide](../docs/BENCHMARK.md) for the workload contracts and methodology,
and the [performance trackers](../docs/PERFORMANCE_REPORTS.md) for current results.
