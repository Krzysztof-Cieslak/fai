# Compiler development tools

The [implementation guide](../docs/BOOTSTRAPPING.md) defines what to verify.
Run the following commands from the repository root on Linux x86-64 with
Python 3.11.4+, Git, the pinned Rust toolchain, Cargo dependencies and `cc`.
The private `compiler` package uses the standard library only.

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

`check` formats in check-only mode, checks and tests the private package with
its frozen graph, then builds `target/bootstrap/stage1/fai-boot`. It runs that
binary in a fresh directory and verifies success and error responses. `main`
returns `Unit`; process success alone cannot establish request success.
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
  fresh databases. `services.json` records the inputs, controls, executable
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
python3 -m unittest discover -s scripts/tests -p test_bootstrap.py
```
